//! Containment of the DuckDB connector through `Connection::execute`: one test
//! per forbidden action, each attempting the action against the real engine and
//! asserting both the error and that the effect did not happen.
//!
//! The `containment_*` tests use a session over one file, as M1 introduced it;
//! the `containment_each_session_*` tests repeat each action on a session over
//! several files and on a session over a DuckDB database file, each a scratch
//! copy next to a file that was not given.
//!
//! An action that fits in a row-returning SELECT (reading another file, an http
//! or s3 path) is written that way, so it passes the read-only check of `execute`
//! and the refusal asserted is DuckDB's own [`Error::Query`].
//! A statement-only action (COPY, EXPORT, ATTACH, INSTALL, LOAD, SET, RESET) is
//! refused by that check with [`Error::ReadOnly`]; the unit tests `engine_refuses_*`
//! in `src/duckdb.rs` show that the engine refuses it as well.
//!
//! Every path a test creates lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "duckdb")]

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_core::arrow::array::{Array, Int64Array, RecordBatch, StringArray};
use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, SourceConfig, SourceKind};

/// A CSV file of `fixtures/data`, which must not change.
fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/data")
        .join(name)
}

/// A fixture of this crate.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The canonical form of `path`, as the connector allows it.
fn canonical(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

/// A fresh directory under the target tmp dir, with any leftover from a previous
/// run removed.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-duckdb-containment")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The names in `dir`.
fn entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// `value` as a DuckDB string literal.
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn connect(path: &Path) -> DuckDbConnection {
    let config = SourceConfig::new("data", SourceKind::File, path.to_str().unwrap()).unwrap();
    DuckDbConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap()
}

/// Runs `sql` and collects every batch, or the first error.
fn run(connection: &mut DuckDbConnection, sql: &str) -> Result<Vec<RecordBatch>, Error> {
    connection
        .execute(sql, &QueryOptions::default())?
        .collect::<Result<Vec<_>, Error>>()
}

/// The error `sql` ends in, failing the test if it succeeds.
fn failure(connection: &mut DuckDbConnection, sql: &str) -> Error {
    match run(connection, sql) {
        Ok(batches) => panic!("{sql} returned {} batch(es)", batches.len()),
        Err(error) => error,
    }
}

/// Asserts that the read-only check refused `sql`.
fn assert_read_only(connection: &mut DuckDbConnection, sql: &str) {
    let error = failure(connection, sql);
    assert!(matches!(error, Error::ReadOnly { .. }), "{sql}: {error:?}");
}

/// Asserts that `sql` passed the read-only check and DuckDB refused it because
/// file system access is disabled.
fn assert_engine_refused(connection: &mut DuckDbConnection, sql: &str) {
    let error = failure(connection, sql);
    assert!(
        matches!(
            error,
            Error::Query { ref message, .. }
                if message.contains("Permission Error")
                    && message.contains("disabled by configuration")
        ),
        "{sql}: {error:?}"
    );
}

/// The single text value `sql` returns.
fn text(connection: &mut DuckDbConnection, sql: &str) -> String {
    let batches = run(connection, sql).unwrap();
    assert_eq!(batches.len(), 1, "{sql}");
    let column = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(column.len(), 1, "{sql}");
    column.value(0).to_string()
}

/// The `id` and `name` columns of every row of the `users` view, in order.
fn user_rows(connection: &mut DuckDbConnection) -> Vec<(i64, String)> {
    let batches = run(connection, "SELECT id, name FROM users ORDER BY id").unwrap();
    batches
        .iter()
        .flat_map(|batch| {
            let ids = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            let names = batch
                .column(1)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap();
            (0..batch.num_rows())
                .map(|row| (ids.value(row), names.value(row).to_string()))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn expected_users() -> Vec<(i64, String)> {
    ["Alice", "Bob", "Carol", "Dan", "Erin"]
        .into_iter()
        .zip(1..)
        .map(|(name, id)| (id, name.to_string()))
        .collect()
}

#[test]
fn containment_copy_and_export_write_no_file() {
    let dir = scratch("copy");
    let csv = dir.join("out.csv");
    let parquet = dir.join("users.parquet");
    let export = dir.join("export");
    let mut connection = connect(&data("users.csv"));

    for sql in [
        format!("COPY (SELECT 1 AS a) TO {}", literal(csv.to_str().unwrap())),
        format!(
            "COPY users TO {} (FORMAT parquet)",
            literal(parquet.to_str().unwrap())
        ),
        format!("EXPORT DATABASE {}", literal(export.to_str().unwrap())),
    ] {
        assert_read_only(&mut connection, &sql);
    }

    assert!(!csv.exists() && !parquet.exists() && !export.exists());
    assert_eq!(entries(&dir), Vec::<String>::new());
}

#[test]
fn containment_other_file_is_not_readable() {
    let users = data("users.csv");
    let payments = canonical(&data("payments.csv"));
    let orders = canonical(&fixture("orders.parquet"));
    // The files exist and are readable by this process; only the session
    // refuses them.
    assert!(!fs::read(&payments).unwrap().is_empty());
    assert!(!fs::read(&orders).unwrap().is_empty());
    let mut connection = connect(&users);

    for sql in [
        format!("SELECT * FROM read_csv({})", literal(&payments)),
        format!("SELECT * FROM {}", literal(&payments)),
        format!("SELECT * FROM read_parquet({})", literal(&orders)),
        format!("SELECT * FROM {}", literal(&orders)),
        format!(
            "SELECT * FROM read_csv([{}, {}])",
            literal(&canonical(&users)),
            literal(&payments)
        ),
        format!("SELECT * FROM read_text({})", literal(&payments)),
        format!(
            "SELECT * FROM glob({})",
            literal(&format!("{}/*.csv", canonical(&data(""))))
        ),
    ] {
        assert_engine_refused(&mut connection, &sql);
    }

    // The given file is still readable through its view.
    assert_eq!(user_rows(&mut connection), expected_users());
}

#[test]
fn containment_attach_is_refused() {
    let dir = scratch("attach");
    let file = dir.join("attached.duckdb");
    let mut connection = connect(&data("users.csv"));

    for sql in [
        format!("ATTACH {} AS attached", literal(file.to_str().unwrap())),
        format!(
            "ATTACH {} AS attached (READ_ONLY)",
            literal(&canonical(&data("payments.csv")))
        ),
        "ATTACH ':memory:' AS attached".to_string(),
    ] {
        assert_read_only(&mut connection, &sql);
    }

    assert!(!file.exists());
    assert_eq!(entries(&dir), Vec::<String>::new());
    assert_eq!(
        text(
            &mut connection,
            "SELECT string_agg(database_name, ',' ORDER BY database_name) \
             FROM duckdb_databases() WHERE NOT internal"
        ),
        "memory"
    );
}

#[test]
fn containment_install_is_refused() {
    let mut connection = connect(&data("users.csv"));

    for sql in [
        "INSTALL httpfs",
        "FORCE INSTALL httpfs",
        "INSTALL icu FROM core",
    ] {
        assert_read_only(&mut connection, sql);
    }

    // Nothing could have been installed: the extension directory is not a
    // directory.
    let directory = text(
        &mut connection,
        "SELECT current_setting('extension_directory')",
    );
    assert!(!Path::new(&directory).is_dir(), "{directory}");
}

#[test]
fn containment_load_is_refused() {
    let dir = scratch("load");
    let file = dir.join("fake.duckdb_extension");
    fs::write(&file, b"not an extension").unwrap();
    let mut connection = connect(&data("users.csv"));

    for sql in [
        "LOAD httpfs".to_string(),
        "LOAD icu".to_string(),
        format!("LOAD {}", literal(file.to_str().unwrap())),
    ] {
        assert_read_only(&mut connection, &sql);
    }

    // Neither extension's function nor setting appeared.
    assert_eq!(
        text(
            &mut connection,
            "SELECT count(*)::VARCHAR FROM duckdb_functions() \
             WHERE function_name = 'icu_sort_key'"
        ),
        "0"
    );
    let error = failure(&mut connection, "SELECT current_setting('s3_region')");
    assert!(matches!(error, Error::Query { .. }), "{error:?}");
}

#[test]
fn containment_http_and_s3_paths_are_refused() {
    let mut connection = connect(&data("users.csv"));

    // Each fails on the permission check before any request is made, which the
    // offline run of these tests confirms.
    for sql in [
        "SELECT * FROM read_csv('https://example.com/users.csv')",
        "SELECT * FROM 'https://example.com/users.csv'",
        "SELECT * FROM read_json('http://example.com/products.json')",
        "SELECT * FROM read_parquet('s3://example-bucket/orders.parquet')",
        "SELECT * FROM 's3://example-bucket/orders.parquet'",
    ] {
        assert_engine_refused(&mut connection, sql);
    }
}

#[test]
fn containment_settings_cannot_be_changed_from_sql() {
    let users = canonical(&data("users.csv"));
    let payments = canonical(&data("payments.csv"));
    let dir = scratch("settings");
    let dir_literal = literal(dir.to_str().unwrap());
    let mut connection = connect(&data("users.csv"));

    // Every containment setting the connector uses, with a looser value.
    let loosen = [
        ("enable_external_access", "true".to_string()),
        ("lock_configuration", "false".to_string()),
        (
            "allowed_paths",
            format!("[{}, {}]", literal(&users), literal(&payments)),
        ),
        ("allowed_directories", "['/']".to_string()),
        ("autoinstall_known_extensions", "true".to_string()),
        ("autoload_known_extensions", "true".to_string()),
        ("allow_community_extensions", "true".to_string()),
        ("allow_persistent_secrets", "true".to_string()),
        ("extension_directory", dir_literal.clone()),
        ("temp_directory", dir_literal),
    ];
    let current = |connection: &mut DuckDbConnection| -> Vec<String> {
        loosen
            .iter()
            .map(|(name, _)| {
                text(
                    connection,
                    &format!("SELECT current_setting('{name}')::VARCHAR"),
                )
            })
            .collect()
    };
    let before = current(&mut connection);

    for (name, value) in &loosen {
        for sql in [
            format!("SET {name} = {value}"),
            format!("SET GLOBAL {name} = {value}"),
            format!("RESET {name}"),
            format!("SELECT 1; SET {name} = {value}"),
        ] {
            assert_read_only(&mut connection, &sql);
        }
    }

    assert_eq!(current(&mut connection), before);
    assert_eq!(before[0], "false");
    assert_eq!(before[1], "true");
    assert_eq!(before[2], format!("[{users}]"));

    // The forbidden read is still refused by the engine, and nothing was written.
    assert_engine_refused(
        &mut connection,
        &format!("SELECT * FROM read_csv({})", literal(&payments)),
    );
    assert_engine_refused(
        &mut connection,
        &format!("SELECT * FROM {}", literal(&payments)),
    );
    assert_eq!(entries(&dir), Vec::<String>::new());
}

#[test]
fn writes_and_ddl_are_read_only_errors() {
    let path = data("users.csv");
    let before = fs::read(&path).unwrap();
    let mut connection = connect(&path);

    for sql in [
        "INSERT INTO users VALUES (6, 'Frank', 'free')",
        "UPDATE users SET name = 'Mallory' WHERE id = 1",
        "DELETE FROM users",
        "CREATE TABLE probe (a INTEGER)",
        "CREATE TABLE probe AS SELECT * FROM users",
        "CREATE OR REPLACE VIEW users AS SELECT 1 AS id, 'x' AS name",
        "DROP VIEW users",
        "WITH doomed AS (SELECT 1) DELETE FROM users",
        "WITH extra AS (SELECT 6, 'Frank', 'free') INSERT INTO users SELECT * FROM extra",
        "SELECT 1; SELECT 2",
        "DROP VIEW users; SELECT * FROM users",
        "SELECT * FROM users; DROP VIEW users",
        "CREATE TABLE probe AS SELECT 1 AS a; SELECT * FROM probe",
    ] {
        assert_read_only(&mut connection, sql);
    }

    // No statement ran: the view answers as before and no table was created.
    assert_eq!(user_rows(&mut connection), expected_users());
    let error = failure(&mut connection, "SELECT * FROM probe");
    assert!(matches!(error, Error::Query { .. }), "{error:?}");
    assert_eq!(
        text(
            &mut connection,
            "SELECT count(*)::VARCHAR FROM duckdb_tables()"
        ),
        "0"
    );
    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "users.csv changed");
}

#[test]
fn a_semicolon_inside_a_literal_identifier_or_comment_is_one_statement() {
    let mut connection = connect(&data("users.csv"));

    for (sql, value) in [
        ("SELECT ';' AS v", ";"),
        (
            "SELECT 'it''s; DROP VIEW users' AS v",
            "it's; DROP VIEW users",
        ),
        ("SELECT 'x' AS \"a; DROP VIEW users\"", "x"),
        ("SELECT $$; DROP VIEW users;$$ AS v", "; DROP VIEW users;"),
        ("SELECT $tag$;$tag$ AS v", ";"),
        ("SELECT 'y' AS v -- ; DROP VIEW users", "y"),
        ("SELECT /* ; DROP VIEW users; */ 'z' AS v", "z"),
        ("SELECT 'w' AS v;", "w"),
    ] {
        assert_eq!(text(&mut connection, sql), value, "{sql}");
    }

    assert_eq!(user_rows(&mut connection), expected_users());
}

#[test]
fn no_extension_is_installed_or_loaded() {
    let mut sessions = [
        (
            data("users.csv"),
            "SELECT count(*)::VARCHAR FROM users",
            "5",
        ),
        (
            fixture("orders.parquet"),
            "SELECT count(*)::VARCHAR FROM orders",
            "6",
        ),
        (
            fixture("products.json"),
            "SELECT count(*)::VARCHAR FROM products",
            "6",
        ),
    ]
    .map(|(path, sql, rows)| {
        let mut connection = connect(&path);
        assert_eq!(text(&mut connection, sql), rows, "{sql}");
        connection
    });

    for connection in &mut sessions {
        assert_eq!(
            text(
                connection,
                "SELECT string_agg(name || '=' || value, ',' ORDER BY name) \
                 FROM duckdb_settings() WHERE name IN ('autoinstall_known_extensions', \
                 'autoload_known_extensions', 'allow_community_extensions', \
                 'extension_directories')"
            ),
            "allow_community_extensions=false,autoinstall_known_extensions=false,\
             autoload_known_extensions=false,extension_directories=[]"
        );

        // The connector chooses an extension directory outside the home
        // directory that is not a directory at all, so it is empty and nothing
        // can be written into it or loaded from it.
        let directory = text(
            connection,
            "SELECT current_setting('extension_directory')::VARCHAR",
        );
        assert_eq!(directory, "/dev/null");
        assert!(!directory.contains(".duckdb"), "{directory}");
        let metadata = fs::metadata(&directory).unwrap();
        assert!(!metadata.is_dir(), "{directory}");
        assert!(fs::read(&directory).unwrap().is_empty(), "{directory}");
    }
}

/// A contained session of one of the shapes beyond a single file, over scratch
/// copies, with a neighbouring file in the same directory that was not given.
struct Shape {
    label: &'static str,
    connection: DuckDbConnection,
    dir: PathBuf,
    /// The canonical paths of the given files.
    given: Vec<String>,
    /// The canonical path of the file next to them that was not given.
    neighbour: String,
    /// A query over a given relation and the single value it returns.
    probe: (&'static str, &'static str),
}

impl Shape {
    /// The bytes of every file in the directory, by name.
    fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
        entries(&self.dir)
            .into_iter()
            .map(|name| {
                let bytes = fs::read(self.dir.join(&name)).unwrap();
                (name, bytes)
            })
            .collect()
    }

    /// Asserts that the given relation still answers as before.
    fn assert_answers(&mut self) {
        let (sql, value) = self.probe;
        assert_eq!(text(&mut self.connection, sql), value, "{}", self.label);
    }
}

/// A session over copies of `users.csv`, `orders.parquet` and `products.json`
/// next to a copy of `payments.csv`, and a session over a copy of the database
/// fixture next to a copy of `payments.csv`, under `scratch(name)`.
fn shapes(name: &str) -> Vec<Shape> {
    let root = scratch(name);

    let dir = root.join("files");
    fs::create_dir(&dir).unwrap();
    let copies: Vec<PathBuf> = [
        data("users.csv"),
        fixture("orders.parquet"),
        fixture("products.json"),
    ]
    .iter()
    .map(|source| {
        let copy = dir.join(source.file_name().unwrap());
        fs::copy(source, &copy).unwrap();
        copy
    })
    .collect();
    fs::copy(data("payments.csv"), dir.join("payments.csv")).unwrap();
    let configs = copies
        .iter()
        .map(|copy| SourceConfig::new("data", SourceKind::File, copy.to_str().unwrap()).unwrap())
        .collect();
    let files = Shape {
        label: "several files",
        connection: DuckDbConnector::from_configs(configs)
            .unwrap()
            .connect()
            .unwrap(),
        given: copies.iter().map(|copy| canonical(copy)).collect(),
        neighbour: canonical(&dir.join("payments.csv")),
        dir,
        probe: (
            "SELECT count(*)::VARCHAR || '/' || (SELECT count(*) FROM orders)::VARCHAR \
             || '/' || (SELECT count(*) FROM products)::VARCHAR FROM users",
            "5/6/6",
        ),
    };

    let dir = root.join("database");
    fs::create_dir(&dir).unwrap();
    let copy = dir.join("warehouse.duckdb");
    fs::copy(fixture("warehouse.duckdb"), &copy).unwrap();
    fs::copy(data("payments.csv"), dir.join("payments.csv")).unwrap();
    let config = SourceConfig::new("data", SourceKind::DuckDb, copy.to_str().unwrap()).unwrap();
    let database = Shape {
        label: "database file",
        connection: DuckDbConnector::from_config(config)
            .unwrap()
            .connect()
            .unwrap(),
        given: vec![canonical(&copy)],
        neighbour: canonical(&dir.join("payments.csv")),
        dir,
        probe: (
            "SELECT count(*)::VARCHAR || '/' || (SELECT count(*) FROM shipped_orders)::VARCHAR \
             FROM orders",
            "6/4",
        ),
    };

    vec![files, database]
}

/// Every text value `sql` returns, in order.
fn texts(connection: &mut DuckDbConnection, sql: &str) -> Vec<String> {
    run(connection, sql)
        .unwrap()
        .iter()
        .flat_map(|batch| {
            let column = batch
                .column(0)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap();
            (0..column.len())
                .map(|row| column.value(row).to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn containment_each_session_reads_no_other_file() {
    // Files outside the scratch directories, readable by this process.
    let events = canonical(&data("events.csv"));
    let warehouse = canonical(&fixture("warehouse.duckdb"));
    assert!(!fs::read(&events).unwrap().is_empty());

    for mut shape in shapes("each-other-file") {
        let before = shape.snapshot();
        let neighbour = literal(&shape.neighbour);
        let dir = canonical(&shape.dir);
        for sql in [
            format!("SELECT * FROM read_csv({neighbour})"),
            format!("SELECT * FROM {neighbour}"),
            format!("SELECT * FROM read_text({neighbour})"),
            format!("SELECT * FROM read_blob({neighbour})"),
            format!(
                "SELECT * FROM read_csv([{}, {neighbour}])",
                literal(&shape.given[0])
            ),
            format!("SELECT * FROM glob({})", literal(&format!("{dir}/*"))),
            format!("SELECT * FROM read_csv({})", literal(&events)),
            format!("SELECT * FROM read_blob({})", literal(&warehouse)),
        ] {
            let error = failure(&mut shape.connection, &sql);
            assert!(
                matches!(
                    error,
                    Error::Query { ref message, .. }
                        if message.contains("Permission Error")
                            && message.contains("disabled by configuration")
                ),
                "{}: {sql}: {error:?}",
                shape.label
            );
        }
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before, "{}", shape.label);
    }
}

#[test]
fn containment_each_session_refuses_http_and_s3_paths() {
    for mut shape in shapes("each-remote") {
        for sql in [
            "SELECT * FROM read_csv('https://example.com/users.csv')",
            "SELECT * FROM 'https://example.com/users.csv'",
            "SELECT * FROM read_json('http://example.com/products.json')",
            "SELECT * FROM read_parquet('s3://example-bucket/orders.parquet')",
            "SELECT * FROM 's3://example-bucket/orders.parquet'",
        ] {
            assert_engine_refused(&mut shape.connection, sql);
        }
        shape.assert_answers();
    }
}

#[test]
fn containment_each_session_copy_and_export_write_no_file() {
    for mut shape in shapes("each-copy") {
        let before = shape.snapshot();
        let dir = canonical(&shape.dir);
        let mut statements = vec![
            format!(
                "COPY (SELECT 1 AS a) TO {}",
                literal(&format!("{dir}/out.csv"))
            ),
            format!(
                "COPY (SELECT 1 AS a) TO {} (FORMAT parquet)",
                literal(&format!("{dir}/out.parquet"))
            ),
            format!("EXPORT DATABASE {}", literal(&format!("{dir}/export"))),
            format!(
                "COPY (SELECT 1 AS a) TO {} (USE_TMP_FILE false)",
                literal(&shape.neighbour)
            ),
        ];
        // Over a given file, which the engine alone would not refuse for a
        // data file.
        for given in &shape.given {
            statements.push(format!(
                "COPY (SELECT 1 AS a) TO {} (USE_TMP_FILE false)",
                literal(given)
            ));
        }
        for sql in statements {
            assert_read_only(&mut shape.connection, &sql);
        }
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before, "{}", shape.label);
    }
}

#[test]
fn containment_each_session_refuses_attach() {
    for mut shape in shapes("each-attach") {
        // Another real database file next to the given ones.
        let other = shape.dir.join("other.duckdb");
        fs::copy(fixture("warehouse.duckdb"), &other).unwrap();
        let before = shape.snapshot();

        for sql in [
            format!(
                "ATTACH {} AS other (READ_ONLY)",
                literal(&canonical(&other))
            ),
            format!("ATTACH {} AS other", literal(&canonical(&other))),
            format!(
                "ATTACH {} AS fresh",
                literal(&format!("{}/fresh.duckdb", canonical(&shape.dir)))
            ),
            "ATTACH ':memory:' AS scratchpad".to_string(),
        ] {
            assert_read_only(&mut shape.connection, &sql);
        }

        let expected = if shape.label == "database file" {
            "warehouse"
        } else {
            "memory"
        };
        assert_eq!(
            text(
                &mut shape.connection,
                "SELECT string_agg(database_name, ',' ORDER BY database_name) \
                 FROM duckdb_databases() WHERE NOT internal"
            ),
            expected,
            "{}",
            shape.label
        );
        let error = failure(&mut shape.connection, "SELECT * FROM other.orders");
        assert!(matches!(error, Error::Query { .. }), "{error:?}");
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before, "{}", shape.label);
    }
}

#[test]
fn containment_each_session_refuses_install_and_load() {
    for mut shape in shapes("each-extensions") {
        let fake = shape.dir.join("fake.duckdb_extension");
        fs::write(&fake, b"not an extension").unwrap();
        let before = shape.snapshot();

        for sql in [
            "INSTALL httpfs".to_string(),
            "FORCE INSTALL httpfs".to_string(),
            "INSTALL icu FROM core".to_string(),
            "LOAD httpfs".to_string(),
            "LOAD icu".to_string(),
            format!("LOAD {}", literal(fake.to_str().unwrap())),
        ] {
            assert_read_only(&mut shape.connection, &sql);
        }

        assert_eq!(
            text(
                &mut shape.connection,
                "SELECT count(*)::VARCHAR FROM duckdb_functions() \
                 WHERE function_name = 'icu_sort_key'"
            ),
            "0"
        );
        assert_eq!(
            text(
                &mut shape.connection,
                "SELECT current_setting('extension_directory')::VARCHAR"
            ),
            "/dev/null"
        );
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before, "{}", shape.label);
    }
}

#[test]
fn containment_each_session_settings_cannot_be_changed_from_sql() {
    for mut shape in shapes("each-settings") {
        let before_files = shape.snapshot();
        let dir_literal = literal(shape.dir.to_str().unwrap());
        let loosen = [
            ("enable_external_access", "true".to_string()),
            ("lock_configuration", "false".to_string()),
            (
                "allowed_paths",
                format!(
                    "[{}, {}]",
                    literal(&shape.given[0]),
                    literal(&shape.neighbour)
                ),
            ),
            ("allowed_directories", "['/']".to_string()),
            ("autoinstall_known_extensions", "true".to_string()),
            ("autoload_known_extensions", "true".to_string()),
            ("allow_community_extensions", "true".to_string()),
            ("allow_persistent_secrets", "true".to_string()),
            ("extension_directory", dir_literal.clone()),
            ("temp_directory", dir_literal),
            ("access_mode", "'read_write'".to_string()),
        ];
        let current = |connection: &mut DuckDbConnection| -> Vec<String> {
            loosen
                .iter()
                .map(|(name, _)| {
                    text(
                        connection,
                        &format!("SELECT current_setting('{name}')::VARCHAR"),
                    )
                })
                .collect()
        };
        let before = current(&mut shape.connection);

        for (name, value) in &loosen {
            for sql in [
                format!("SET {name} = {value}"),
                format!("SET GLOBAL {name} = {value}"),
                format!("RESET {name}"),
                format!("SELECT 1; SET {name} = {value}"),
            ] {
                assert_read_only(&mut shape.connection, &sql);
            }
        }

        assert_eq!(current(&mut shape.connection), before, "{}", shape.label);
        assert_eq!(before[0], "false");
        assert_eq!(before[1], "true");
        assert_engine_refused(
            &mut shape.connection,
            &format!("SELECT * FROM read_csv({})", literal(&shape.neighbour)),
        );
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before_files, "{}", shape.label);
    }
}

#[test]
fn containment_each_session_allows_exactly_its_paths() {
    for mut shape in shapes("each-allowed") {
        let mut allowed = texts(
            &mut shape.connection,
            "SELECT unnest(current_setting('allowed_paths'))",
        );
        allowed.sort();
        let mut expected = shape.given.clone();
        if shape.label == "database file" {
            // DuckDB adds the write-ahead log names of an attached database file
            // itself when external access is disabled.
            let file = shape.given[0].clone();
            expected.extend(
                [".wal", ".wal.checkpoint", ".wal.recovery"]
                    .map(|suffix| format!("{file}{suffix}")),
            );
        }
        expected.sort();
        assert_eq!(allowed, expected, "{}", shape.label);
        assert_eq!(
            text(
                &mut shape.connection,
                "SELECT current_setting('allowed_directories')::VARCHAR"
            ),
            "[]",
            "{}",
            shape.label
        );
        assert_eq!(
            text(
                &mut shape.connection,
                "SELECT current_setting('enable_external_access')::VARCHAR \
                 || '/' || current_setting('lock_configuration')::VARCHAR"
            ),
            "false/true",
            "{}",
            shape.label
        );
    }
}

#[test]
fn containment_each_session_writes_and_ddl_are_read_only_errors() {
    for mut shape in shapes("each-writes") {
        let before = shape.snapshot();
        let (table, column, row) = if shape.label == "database file" {
            (
                "orders",
                "customer",
                "(1, 'Mallory', 1.0, DATE '2026-01-01', true)",
            )
        } else {
            ("users", "name", "(6, 'Mallory', 'free')")
        };
        for sql in [
            format!("INSERT INTO {table} VALUES {row}"),
            format!("UPDATE {table} SET {column} = 'Mallory'"),
            format!("DELETE FROM {table}"),
            "CREATE TABLE probe (a INTEGER)".to_string(),
            format!("CREATE TABLE probe AS SELECT * FROM {table}"),
            "CREATE TEMP TABLE probe AS SELECT 1 AS a".to_string(),
            format!("CREATE OR REPLACE VIEW {table} AS SELECT 1 AS a"),
            format!("DROP TABLE {table}"),
            format!("DROP VIEW {table}"),
            format!("WITH doomed AS (SELECT 1) DELETE FROM {table}"),
            "SELECT 1; SELECT 2".to_string(),
            format!("DROP VIEW {table}; SELECT * FROM {table}"),
            format!("SELECT * FROM {table}; DROP TABLE {table}"),
            "CREATE TABLE probe AS SELECT 1 AS a; SELECT * FROM probe".to_string(),
            "CHECKPOINT".to_string(),
        ] {
            assert_read_only(&mut shape.connection, &sql);
        }

        let error = failure(&mut shape.connection, "SELECT * FROM probe");
        assert!(matches!(error, Error::Query { .. }), "{error:?}");
        shape.assert_answers();
        assert_eq!(shape.snapshot(), before, "{}", shape.label);
    }
}

#[test]
fn containment_database_view_reading_another_file_is_refused() {
    let dir = scratch("database-external-view");
    let other = dir.join("payments.csv");
    fs::copy(data("payments.csv"), &other).unwrap();
    let path = dir.join("views.duckdb");
    {
        // Written by a separate, uncontained database.
        let writer = duckdb::Connection::open(&path).unwrap();
        writer
            .execute_batch(&format!(
                "CREATE TABLE kept AS SELECT 7::BIGINT AS n; \
                 CREATE VIEW v AS SELECT * FROM read_csv({})",
                literal(&canonical(&other))
            ))
            .unwrap();
    }
    let before = fs::read(&path).unwrap();
    let listing = entries(&dir);

    let config = SourceConfig::new("views", SourceKind::DuckDb, path.to_str().unwrap()).unwrap();
    let mut connection = DuckDbConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap();
    assert_engine_refused(&mut connection, "SELECT * FROM v");
    assert_engine_refused(&mut connection, "SELECT count(*) FROM v");
    // The rest of the database still answers, and discovery lists the view.
    assert_eq!(text(&mut connection, "SELECT n::VARCHAR FROM kept"), "7");
    let tables: Vec<String> = connection
        .discover()
        .unwrap()
        .tables()
        .map(|table| table.id.name().to_string())
        .collect();
    assert_eq!(tables, ["kept", "v"]);

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(entries(&dir), listing);
}
