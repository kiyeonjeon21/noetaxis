//! `noetaxis schema <PATH>` run as a real process against the committed fixture.
//!
//! The fixture is only ever read; every path these tests create lives under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/sample.db"
);

/// The workspace manifest: an existing, non-empty file that is not a SQLite database.
const NOT_SQLITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");

/// The complete schema of `sample.sql`, in the connector's order: tables by name,
/// columns by position, then primary key, unique constraints and foreign keys.
const EXPECTED: &str = r#"table "main"."Customers"
  1 "Customer ID" INTEGER NULL
  2 "email" VARCHAR(40) NOT NULL
  3 "Display Name" TEXT NULL
  4 "is_active" BOOLEAN NOT NULL
  5 "created_at" TIMESTAMP NULL
  6 "notes" (none) NULL
  PRIMARY KEY ("Customer ID")
  UNIQUE ("email")

table "main"."OrderItems"
  1 "order_id" INTEGER NOT NULL
  2 "line_no" INTEGER NOT NULL
  3 "sku" TEXT NOT NULL
  4 "quantity" INTEGER NOT NULL
  5 "unit_price" DECIMAL(10,2) NULL
  PRIMARY KEY ("order_id", "line_no")
  FOREIGN KEY ("sku") REFERENCES "main"."Products" ("sku")
  FOREIGN KEY ("order_id") REFERENCES "main"."Orders" ("id")

table "main"."Orders"
  1 "id" INTEGER NOT NULL
  2 "Customer ID" INTEGER NOT NULL
  3 "region" TEXT NOT NULL
  4 "order_number" INTEGER NOT NULL
  5 "placed_at" TIMESTAMP NOT NULL
  6 "total" DECIMAL(10,2) NULL
  PRIMARY KEY ("id")
  UNIQUE ("region", "order_number")
  FOREIGN KEY ("Customer ID") REFERENCES "main"."Customers" ("Customer ID")

table "main"."Products"
  1 "sku" TEXT NOT NULL
  2 "name" TEXT NOT NULL
  3 "price" DECIMAL(10,2) NOT NULL
  4 "thumbnail" BLOB NULL
  PRIMARY KEY ("sku")

table "main"."Shipments"
  1 "id" INTEGER NULL
  2 "order_id" INTEGER NOT NULL
  3 "line_no" INTEGER NOT NULL
  4 "shipped_at" TIMESTAMP NULL
  PRIMARY KEY ("id")
  FOREIGN KEY ("order_id", "line_no") REFERENCES "main"."OrderItems" ("order_id", "line_no")
"#;

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn sidecars(path: &str) -> Vec<PathBuf> {
    ["-journal", "-wal", "-shm"]
        .iter()
        .map(|suffix| PathBuf::from(format!("{path}{suffix}")))
        .filter(|sidecar| sidecar.exists())
        .collect()
}

/// Runs `schema` on a path that must fail and checks the failure is a clean,
/// structured error rather than a panic.
fn assert_clean_failure(path: &str) {
    let output = noetaxis(&["schema", path]);
    let stderr = text(&output.stderr);

    assert!(!output.status.success(), "exit status: {}", output.status);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "stdout: {}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "stderr: {stderr}");
    assert!(
        stderr.contains(path),
        "stderr does not name {path}: {stderr}"
    );
    assert!(!stderr.contains("panicked at"), "stderr: {stderr}");
    assert!(!stderr.contains("RUST_BACKTRACE"), "stderr: {stderr}");
}

#[test]
fn schema_prints_the_complete_fixture_schema() {
    let output = noetaxis(&["schema", FIXTURE]);

    assert!(output.status.success(), "stderr: {}", text(&output.stderr));
    assert!(output.stderr.is_empty(), "stderr: {}", text(&output.stderr));
    assert_eq!(text(&output.stdout), EXPECTED);
}

#[test]
fn schema_lists_every_declared_constraint_kind() {
    let stdout = text(&noetaxis(&["schema", FIXTURE]).stdout);

    for line in [
        "table \"main\".\"Customers\"",
        "table \"main\".\"Orders\"",
        "table \"main\".\"Products\"",
        "table \"main\".\"OrderItems\"",
        "table \"main\".\"Shipments\"",
        "  6 \"notes\" (none) NULL",
        "  2 \"email\" VARCHAR(40) NOT NULL",
        "  PRIMARY KEY (\"order_id\", \"line_no\")",
        "  FOREIGN KEY (\"order_id\", \"line_no\") REFERENCES \"main\".\"OrderItems\" (\"order_id\", \"line_no\")",
        "  FOREIGN KEY (\"Customer ID\") REFERENCES \"main\".\"Customers\" (\"Customer ID\")",
        "  UNIQUE (\"region\", \"order_number\")",
    ] {
        assert!(
            stdout.lines().any(|candidate| candidate == line),
            "missing line {line:?} in:\n{stdout}"
        );
    }
}

#[test]
fn schema_preserves_identifier_case_and_spacing() {
    let stdout = text(&noetaxis(&["schema", FIXTURE]).stdout);

    assert!(stdout.contains("OrderItems"));
    assert!(stdout.contains("Customer ID"));
    assert!(!stdout.contains("orderitems"));
    assert!(!stdout.contains("ORDERITEMS"));
    assert!(!stdout.contains("customer_id"));
}

#[test]
fn schema_output_is_deterministic() {
    let first = noetaxis(&["schema", FIXTURE]);
    let second = noetaxis(&["schema", FIXTURE]);

    assert!(first.status.success());
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn schema_leaves_the_fixture_untouched() {
    let before = fs::read(FIXTURE).unwrap();

    let output = noetaxis(&["schema", FIXTURE]);

    assert!(output.status.success(), "stderr: {}", text(&output.stderr));
    assert_eq!(fs::read(FIXTURE).unwrap(), before);
    assert_eq!(sidecars(FIXTURE), Vec::<PathBuf>::new());
}

#[test]
fn schema_of_a_missing_file_fails_cleanly_without_creating_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-schema/no-such-dir");
    assert!(!dir.exists(), "{} must not exist", dir.display());
    let missing = dir.join("missing.db");
    let missing = missing.to_str().unwrap();

    assert_clean_failure(missing);

    assert!(!Path::new(missing).exists());
    assert!(!dir.exists());
}

#[test]
fn schema_of_a_file_that_is_not_sqlite_fails_cleanly() {
    let before = fs::read(NOT_SQLITE).unwrap();
    assert!(!before.is_empty());

    assert_clean_failure(NOT_SQLITE);

    assert_eq!(fs::read(NOT_SQLITE).unwrap(), before);
    assert_eq!(sidecars(NOT_SQLITE), Vec::<PathBuf>::new());
}

#[test]
fn help_mentions_the_schema_command() {
    let output = noetaxis(&["--help"]);

    assert!(output.status.success());
    let stdout = text(&output.stdout);
    assert!(stdout.contains("schema"), "help: {stdout}");

    let output = noetaxis(&["schema", "--help"]);
    assert!(output.status.success());
    assert!(text(&output.stdout).contains("<PATH>"));
}
