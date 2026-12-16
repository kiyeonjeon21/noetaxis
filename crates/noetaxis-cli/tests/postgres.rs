//! `noetaxis schema`, `noetaxis query`, `noetaxis profile` and
//! `noetaxis discover` run as real processes against the PostgreSQL fixture
//! server: the fixture schema, exact query output for every Arrow type the
//! connector produces, the read-only refusals, the profile and relationship
//! documents with their exactness, observations and declared and inferred
//! relationships, and the password, which no output ever holds, nor the graph
//! file `discover --graph` writes and its `graph show` and `graph export`.
//!
//! The server and the fixture are those of the core tests, through their shared
//! support module, which also decides when these tests skip or fail.
//! Every process starts without `PGPASSWORD`, unless the case sets it.

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use postgres_support::{READER_PASSWORD, Server, Url, server};

/// The schema of the fixture as `noetaxis schema` prints it.
const FIXTURE_SCHEMA: &str = r#"table "analytics"."events"
  1 "id" integer NOT NULL
  2 "customer_id" integer NULL
  3 "kind" text NOT NULL
  4 "payload" text NULL
  CONSTRAINT "events_pkey" PRIMARY KEY ("id")
  CONSTRAINT "events_customer_id_fkey" FOREIGN KEY ("customer_id") REFERENCES "shop"."customers" ("id")

table "analytics"."type_samples"
  1 "id" integer NOT NULL
  2 "flag" boolean NULL
  3 "small" smallint NULL
  4 "medium" integer NULL
  5 "large" bigint NULL
  6 "ratio" real NULL
  7 "measure" double precision NULL
  8 "price" numeric(10,2) NULL
  9 "amount" numeric NULL
  10 "wide" numeric(50,10) NULL
  11 "label" text NULL
  12 "code" character varying(8) NULL
  13 "fixed" character(4) NULL
  14 "payload" bytea NULL
  15 "day" date NULL
  16 "clock" time without time zone NULL
  17 "moment" timestamp without time zone NULL
  18 "instant" timestamp with time zone NULL
  19 "span" interval NULL
  20 "token" uuid NULL
  21 "doc" json NULL
  22 "docb" jsonb NULL
  23 "status" shop.order_status NULL
  24 "counts" integer[] NULL
  25 "tags" text[] NULL
  CONSTRAINT "type_samples_pkey" PRIMARY KEY ("id")

table "ledger"."accounts"
  1 "id" integer NOT NULL
  2 "holder" text NOT NULL
  CONSTRAINT "accounts_pkey" PRIMARY KEY ("id")

table "ledger"."payroll"
  1 "id" integer NOT NULL
  2 "salary" bigint NOT NULL
  CONSTRAINT "payroll_pkey" PRIMARY KEY ("id")

table "ledger"."statements"
  1 "id" integer NOT NULL
  2 "account_id" integer NOT NULL
  3 "period" date NOT NULL
  CONSTRAINT "statements_pkey" PRIMARY KEY ("id")

table "ledger"."transfers"
  1 "id" integer NOT NULL
  2 "payer" integer NOT NULL
  3 "cents" bigint NOT NULL
  CONSTRAINT "transfers_pkey" PRIMARY KEY ("id")
  CONSTRAINT "transfers_payer_fkey" FOREIGN KEY ("payer") REFERENCES "ledger"."accounts" ("id")

table "shop"."OrderItems"
  1 "order_id" bigint NOT NULL
  2 "product_id" integer NOT NULL
  3 "quantity" smallint NOT NULL
  4 "unitPrice" numeric(10,2) NOT NULL
  CONSTRAINT "OrderItems_pkey" PRIMARY KEY ("order_id", "product_id")
  CONSTRAINT "OrderItems_order_id_fkey" FOREIGN KEY ("order_id") REFERENCES "shop"."orders" ("id")
  CONSTRAINT "OrderItems_product_id_fkey" FOREIGN KEY ("product_id") REFERENCES "shop"."products" ("id")

table "shop"."audit_log"
  1 "message" text NOT NULL

table "shop"."customer_orders"
  1 "customer_id" integer NULL
  2 "customer_name" text NULL
  3 "order_id" bigint NULL
  4 "status" text NULL

table "shop"."customers"
  1 "id" integer NOT NULL
  2 "email" character varying(40) NOT NULL
  3 "name" text NOT NULL
  4 "city" text NULL
  CONSTRAINT "customers_pkey" PRIMARY KEY ("id")
  CONSTRAINT "customers_email_key" UNIQUE ("email")

table "shop"."orders"
  1 "id" bigint NOT NULL
  2 "customer_id" integer NOT NULL
  3 "status" text NOT NULL
  4 "note" text NULL
  CONSTRAINT "orders_pkey" PRIMARY KEY ("id")
  CONSTRAINT "orders_customer_id_fkey" FOREIGN KEY ("customer_id") REFERENCES "shop"."customers" ("id")

table "shop"."products"
  1 "id" integer NOT NULL
  2 "sku" text NOT NULL
  3 "title" text NOT NULL
  4 "price" numeric(10,2) NOT NULL
  5 "active" boolean NOT NULL
  6 "description" text NULL
  CONSTRAINT "products_pkey" PRIMARY KEY ("id")
  CONSTRAINT "products_sku_key" UNIQUE ("sku")
"#;

/// The query of AC-9 over the fixture's products.
const PRODUCTS: &str = "SELECT id, sku, price, active, description FROM shop.products ORDER BY id";

/// The write the client-side check refuses and the write through a function
/// the server refuses.
const WRITES: [&str; 2] = [
    "INSERT INTO shop.audit_log (message) VALUES ('x')",
    "SELECT shop.record_audit('x')",
];

/// The superuser password of the fixture server, as the fixture script sets it.
const SUPERUSER_PASSWORD_FRAGMENT: &str = "fixture-password";

/// Runs `noetaxis` with `args`, without `PGPASSWORD` unless `pgpassword` sets it.
fn noetaxis(args: &[&str], pgpassword: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxis"));
    command.args(args).env_remove("PGPASSWORD");
    if let Some(password) = pgpassword {
        command.env("PGPASSWORD", password);
    }
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout of a command that must succeed without writing to stderr.
fn success(args: &[&str], pgpassword: Option<&str>) -> String {
    let output = noetaxis(args, pgpassword);
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout)
}

/// Checks that `output` is a clean failure: exit 1, empty stdout and one
/// `error:` line on stderr, which it returns.
fn failure(output: &Output) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(output.stdout.is_empty(), "stdout: {}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "stderr: {stderr}");
    assert!(!stderr.contains("panicked at"), "stderr: {stderr}");
    stderr
}

/// Percent-encodes everything but unreserved characters, as the URLs of the
/// support module are encoded.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// The texts that must not appear in any output for `password`: the password,
/// its percent-encoded form, and every run of six characters of either that
/// holds a character other than an ASCII letter, a digit or `_`, such as
/// `s/pw:4` or `%2Fpw%`, so a fragment is caught while a plain word the output
/// may hold for another reason, such as `reader`, is not.
fn leaks(password: &str) -> Vec<String> {
    let encoded = encode(password);
    let mut texts = vec![password.to_string(), encoded.clone()];
    for text in [password, encoded.as_str()] {
        let characters: Vec<char> = text.chars().collect();
        texts.extend(
            characters
                .windows(6)
                .filter(|window| {
                    window
                        .iter()
                        .any(|character| !character.is_ascii_alphanumeric() && *character != '_')
                })
                .map(|window| window.iter().collect::<String>()),
        );
    }
    texts
}

/// Checks that neither stdout nor stderr of `output` holds `password` in any
/// form of [`leaks`].
fn assert_no_password(output: &Output, password: &str, case: &str) {
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);
    for leak in leaks(password)
        .iter()
        .map(String::as_str)
        .chain([SUPERUSER_PASSWORD_FRAGMENT])
    {
        assert!(!stdout.contains(leak), "{case}: stdout holds {leak:?}");
        assert!(!stderr.contains(leak), "{case}: stderr holds {leak:?}");
    }
}

/// The reader URL without a password.
fn reader_without_password(server: &Server) -> Url {
    Url {
        password: None,
        ..server.reader()
    }
}

/// One way of giving the reader's password.
struct PasswordSource {
    /// Where the password is: `userinfo`, `parameter` or `PGPASSWORD`.
    case: &'static str,
    /// The URL, holding the password in the first two cases.
    url: String,
    /// The value of `PGPASSWORD`, set only in the last case.
    pgpassword: Option<String>,
}

/// The ways of giving `password` as the reader's: in the userinfo, in the
/// `password` parameter and only in `PGPASSWORD`.
fn password_sources(server: &Server, password: &str) -> [PasswordSource; 3] {
    let without = reader_without_password(server).build();
    [
        PasswordSource {
            case: "userinfo",
            url: Url {
                password: Some(password.to_string()),
                ..server.reader()
            }
            .build(),
            pgpassword: None,
        },
        PasswordSource {
            case: "parameter",
            url: format!("{without}&password={}", encode(password)),
            pgpassword: None,
        },
        PasswordSource {
            case: "PGPASSWORD",
            url: without,
            pgpassword: Some(password.to_string()),
        },
    ]
}

/// `url` with its `postgres://` scheme written as `postgresql://`.
fn postgresql(url: &str) -> String {
    let rest = url.strip_prefix("postgres://").unwrap();
    format!("postgresql://{rest}")
}

#[test]
fn schema_prints_the_fixture_for_both_schemes() {
    let Some(server) = server() else { return };
    let admin = Url {
        password: None,
        ..server.admin()
    }
    .build();
    for (url, pgpassword) in [
        (server.reader().build(), None),
        (postgresql(&server.reader().build()), None),
        (admin.clone(), Some(server.password.as_str())),
        (postgresql(&admin), Some(server.password.as_str())),
    ] {
        let stdout = success(&["schema", &url], pgpassword);
        assert_eq!(stdout, FIXTURE_SCHEMA, "{url}");
        for system in ["\"pg_catalog\"", "\"information_schema\"", "\"pg_toast\""] {
            assert!(!stdout.contains(system), "{url}: {system}");
        }
    }
}

#[test]
fn query_prints_the_fixture_products_exactly() {
    let Some(server) = server() else { return };
    let url = server.reader().build();
    let expected = concat!(
        "id\tsku\tprice\tactive\tdescription\n",
        "1\t'KB-01'\t49.90\ttrue\t'Mechanical keyboard'\n",
        "2\t'MS-01'\t19.50\ttrue\tNULL\n",
        "3\t'MN-01'\t189.00\tfalse\t'27 inch monitor'\n",
    );
    assert_eq!(success(&["query", &url, PRODUCTS], None), expected);
    assert_eq!(
        success(&["query", &postgresql(&url), PRODUCTS], None),
        expected
    );
}

#[test]
fn query_prints_every_mapped_type_losslessly() {
    let Some(server) = server() else { return };
    let url = server.reader().build();

    let stdout = success(
        &[
            "query",
            &url,
            "SELECT * FROM analytics.type_samples ORDER BY id",
        ],
        None,
    );
    let header = [
        "id", "flag", "small", "medium", "large", "ratio", "measure", "price", "amount", "wide",
        "label", "code", "fixed", "payload", "day", "clock", "moment", "instant", "span", "token",
        "doc", "docb", "status", "counts", "tags",
    ];
    let rows: [[&str; 25]; 5] = [
        [
            "1",
            "true",
            "-32768",
            "2147483647",
            "-9223372036854775808",
            "1.5",
            "-2.25",
            "49.90",
            "123.4500",
            "1234567890123456789012345678901234567890.0123456789",
            "'café'",
            "'AB-12'",
            "'xy  '",
            "x'00ff10'",
            "2026-03-01",
            "13:45:30.123456",
            "2026-03-01T09:30:00.123456",
            "2026-03-01T00:30:00.123456Z",
            "P1Y2M3DT4H5M6.789S",
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
            "'{\"b\": 1,  \"a\": [true, null]}'",
            "'{\"a\": [true, null], \"b\": 1}'",
            "'shipped'",
            "[1, NULL, 3]",
            "['a', NULL, 'c d']",
        ],
        [
            "2", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL",
            "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL",
            "NULL", "NULL", "NULL",
        ],
        [
            "3",
            "false",
            "0",
            "-1",
            "0",
            "NaN",
            "NaN",
            "-0.05",
            "NaN",
            "-0.0000000001",
            "''",
            "''",
            "'    '",
            "x''",
            "1970-01-01",
            "00:00:00",
            "1970-01-01T00:00:00",
            "1999-12-31T23:59:59.999999Z",
            "P-1DT-0.000001S",
            "'00000000-0000-0000-0000-000000000000'",
            "'null'",
            "'[]'",
            "'pending'",
            "[]",
            "[NULL]",
        ],
        [
            "4", "NULL", "NULL", "NULL", "NULL", "9.0e+999", "9.0e+999", "NULL", "Infinity",
            "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL", "NULL",
            "NULL", "NULL", "NULL", "NULL", "NULL",
        ],
        [
            "5",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "-9.0e+999",
            "-9.0e+999",
            "NULL",
            "-Infinity",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
        ],
    ];
    let mut expected = format!("{}\n", header.join("\t"));
    for row in rows {
        expected.push_str(&row.join("\t"));
        expected.push('\n');
    }
    assert_eq!(stdout, expected);

    // Lists of the other element types, a NULL list, the `name` type and text
    // that needs escaping inside a list.
    let stdout = success(
        &[
            "query",
            &url,
            "SELECT ARRAY[1.50, NULL]::numeric(10,2)[] AS prices, \
             ARRAY[TIMESTAMPTZ '2026-03-01 09:30:00+09', NULL] AS instants, \
             ARRAY[1.5::numeric, 'NaN'] AS amounts, \
             ARRAY[DATE '2026-03-01'] AS days, \
             ARRAY[INTERVAL '1 day', NULL] AS spans, \
             ARRAY[E'a\\tb', 'it''s, too'] AS texts, \
             ARRAY['\\x01'::bytea] AS blobs, \
             NULL::integer[] AS nothing, \
             'x'::name AS n, \
             ARRAY[1.5::real, 'NaN'] AS reals",
        ],
        None,
    );
    assert_eq!(
        stdout,
        concat!(
            "prices\tinstants\tamounts\tdays\tspans\ttexts\tblobs\tnothing\tn\treals\n",
            "[1.50, NULL]\t[2026-03-01T00:30:00Z, NULL]\t[1.5, NaN]\t[2026-03-01]\t",
            "[P1D, NULL]\t['a'||char(9)||'b', 'it''s, too']\t[x'01']\tNULL\t'x'\t[1.5, NaN]\n",
        )
    );
}

#[test]
fn writes_are_refused_and_leave_the_table_unchanged() {
    let Some(server) = server() else { return };
    let url = server.reader().build();
    for sql in WRITES {
        let stderr = failure(&noetaxis(&["query", &url, sql], None));
        assert!(
            stderr.starts_with("error: read-only source:"),
            "{sql}: {stderr}"
        );
    }
    assert_eq!(
        success(
            &["query", &url, "SELECT count(*) FROM shop.audit_log"],
            None
        ),
        "count\n2\n"
    );
}

#[test]
fn successful_commands_never_print_the_password() {
    let Some(server) = server() else { return };
    for source in password_sources(server, READER_PASSWORD) {
        let url = source.url.as_str();
        let pgpassword = source.pgpassword.as_deref();
        for args in [
            vec!["schema", url],
            vec!["query", url, "SELECT current_user AS who"],
            vec!["query", "--route", url, "SELECT 1"],
        ] {
            let case = format!("{} {args:?}", source.case);
            let output = noetaxis(&args, pgpassword);
            assert!(output.status.success(), "{case}: {}", text(&output.stderr));
            assert!(output.stderr.is_empty(), "{case}");
            assert_no_password(&output, READER_PASSWORD, &case);
        }
        assert_eq!(
            success(&["query", url, "SELECT current_user AS who"], pgpassword),
            "who\n'noetaxis_reader'\n",
            "{}",
            source.case
        );
        let route = success(&["query", "--route", url, "SELECT 1"], pgpassword);
        assert!(
            route.starts_with(&format!(
                "engine: native PostgreSQL\nsource: postgres://{}:{}/{}\nreason: ",
                server.host, server.port, server.dbname
            )),
            "{}: {route}",
            source.case
        );
    }
}

/// What a failing command must report besides its one `error:` line.
#[derive(Debug, Clone, Copy)]
enum Expected {
    /// The server refused the password.
    Authentication,
    /// Nothing listens at the address.
    Unreachable,
    /// The query names a missing table.
    MissingTable,
    /// The result has a column of a type without an Arrow mapping.
    Unsupported,
    /// The client-side check or the server refused a write.
    ReadOnly,
}

impl Expected {
    fn check(self, stderr: &str, case: &str) {
        let holds = match self {
            Self::Authentication => stderr.contains("28P01"),
            Self::Unreachable => stderr.contains("127.0.0.1:1/"),
            Self::MissingTable => stderr.contains("no_such_table"),
            Self::Unsupported => stderr.contains("`spot`") && stderr.contains("`point`"),
            Self::ReadOnly => stderr.starts_with("error: read-only source:"),
        };
        assert!(holds, "{case}: expected {self:?}, got {stderr}");
    }
}

#[test]
fn failing_commands_never_print_the_password() {
    let Some(server) = server() else { return };
    let wrong = "wrong@pass/word:7% x";
    let address = format!("{}:{}", server.host, server.port);
    let mut cases: Vec<(String, Vec<String>, Option<String>, Expected)> = Vec::new();

    for source in password_sources(server, wrong) {
        for args in [
            vec!["query".to_string(), source.url.clone(), "SELECT 1".into()],
            vec!["schema".to_string(), source.url.clone()],
            vec!["profile".to_string(), source.url.clone()],
            vec!["discover".to_string(), source.url.clone()],
        ] {
            cases.push((
                format!("wrong password in {}", source.case),
                args,
                source.pgpassword.clone(),
                Expected::Authentication,
            ));
        }
    }
    for source in password_sources(server, READER_PASSWORD) {
        let unreachable = source.url.replace(&address, "127.0.0.1:1");
        assert_ne!(unreachable, source.url);
        let query = |sql: &str| vec!["query".to_string(), source.url.clone(), sql.to_string()];
        for (what, args, expected) in [
            (
                "unreachable server",
                vec!["query".to_string(), unreachable.clone(), "SELECT 1".into()],
                Expected::Unreachable,
            ),
            (
                "unreachable server",
                vec!["schema".to_string(), unreachable.clone()],
                Expected::Unreachable,
            ),
            (
                "unreachable server",
                vec!["profile".to_string(), unreachable.clone()],
                Expected::Unreachable,
            ),
            (
                "unreachable server",
                vec!["discover".to_string(), unreachable.clone()],
                Expected::Unreachable,
            ),
            (
                "failing SQL",
                query("SELECT * FROM no_such_table"),
                Expected::MissingTable,
            ),
            (
                "unsupported type",
                query("SELECT point(1, 2) AS spot"),
                Expected::Unsupported,
            ),
            (
                "client read-only refusal",
                query(WRITES[0]),
                Expected::ReadOnly,
            ),
            (
                "server read-only refusal",
                query(WRITES[1]),
                Expected::ReadOnly,
            ),
        ] {
            cases.push((
                format!("{what} with the password in {}", source.case),
                args,
                source.pgpassword.clone(),
                expected,
            ));
        }
    }

    for (case, args, pgpassword, expected) in cases {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let case = format!("{case} {:?}", args[0]);
        let output = noetaxis(&args, pgpassword.as_deref());
        let stderr = failure(&output);
        expected.check(&stderr, &case);
        assert_no_password(&output, wrong, &case);
        assert_no_password(&output, READER_PASSWORD, &case);
    }
}

#[test]
fn a_url_without_a_password_needs_pgpassword() {
    let Some(server) = server() else { return };
    let url = reader_without_password(server).build();
    assert_eq!(
        success(
            &["query", &url, "SELECT current_user AS who"],
            Some(READER_PASSWORD)
        ),
        "who\n'noetaxis_reader'\n"
    );

    for args in [
        vec!["query", url.as_str(), "SELECT current_user AS who"],
        vec!["schema", url.as_str()],
    ] {
        let output = noetaxis(&args, None);
        let stderr = failure(&output);
        assert!(stderr.contains("password missing"), "{args:?}: {stderr}");
        assert_no_password(&output, READER_PASSWORD, &format!("{args:?}"));
    }
}

#[test]
fn max_rows_cuts_the_products_off_with_a_notice_and_status_3() {
    let Some(server) = server() else { return };
    let url = server.reader().build();
    let sql = "SELECT * FROM shop.products ORDER BY id";
    let unlimited = success(&["query", &url, sql], None);
    assert_eq!(unlimited.lines().count(), 4, "{unlimited}");

    for extra in [&[][..], &["--max-batch-rows", "1"][..]] {
        let mut args = vec!["query", "--max-rows", "2"];
        args.extend_from_slice(extra);
        args.extend([url.as_str(), sql]);
        let output = noetaxis(&args, None);
        let stdout = text(&output.stdout);
        let stderr = text(&output.stderr);
        let case = format!("--max-rows 2 {extra:?}");
        assert_eq!(output.status.code(), Some(3), "{case}: {stderr}");
        let expected: String = unlimited.split_inclusive('\n').take(3).collect();
        assert_eq!(stdout, expected, "{case}");
        let mut lines = stderr.lines();
        assert_eq!(
            lines.next(),
            Some("error: row limit of 2 reached: the result was cut off"),
            "{case}: {stderr}"
        );
        assert!(
            lines.next().unwrap_or_default().contains("--max-rows"),
            "{case}: {stderr}"
        );
        assert_eq!(lines.next(), None, "{case}: {stderr}");
        assert_no_password(&output, READER_PASSWORD, &case);
    }

    // A result with exactly as many rows as the limit is whole.
    assert_eq!(
        success(&["query", "--max-rows", "3", &url, sql], None),
        unlimited
    );
}

#[test]
fn statement_timeout_stops_a_long_query_with_status_4() {
    let Some(server) = server() else { return };
    let url = server.reader().build();
    // The first run of a freshly built binary can be slow to start, so a run
    // that must succeed comes first and the timed run measures the query.
    assert_eq!(
        success(&["query", &url, "SELECT 1 AS one"], None),
        "one\n1\n"
    );
    // `pg_sleep` returns `void`, which has no Arrow mapping, so it is called in
    // the FROM clause.
    let args = [
        "query",
        "--statement-timeout-ms",
        "200",
        url.as_str(),
        "SELECT true AS slept FROM pg_sleep(30)",
    ];
    let started = std::time::Instant::now();
    let output = noetaxis(&args, None);
    let elapsed = started.elapsed();
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "{stderr}");
    assert_eq!(stderr, "error: statement timeout of 200 ms exceeded\n");
    assert!(
        stdout.is_empty() || stdout == "slept\n",
        "stdout holds rows:\n{stdout}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "stopped only after {elapsed:?}"
    );
    assert_no_password(&output, READER_PASSWORD, "--statement-timeout-ms 200");

    // A DuckDB limit is refused before any connection is made.
    let output = noetaxis(
        &["query", "--duckdb-threads", "2", &url, "SELECT 1 AS one"],
        None,
    );
    let stderr = failure(&output);
    assert!(stderr.contains("--duckdb-threads"), "{stderr}");
    assert!(stderr.contains("PostgreSQL"), "{stderr}");
    assert_no_password(&output, READER_PASSWORD, "--duckdb-threads on PostgreSQL");
}

/// Every field of a relationship in the `discover` document.
const RELATIONSHIP_FIELDS: [&str; 9] = [
    "key",
    "from",
    "to",
    "confidence",
    "cardinality",
    "signals",
    "kind",
    "provenance",
    "observedAt",
];

/// Every field of a table in the `profile` document.
const TABLE_FIELDS: [&str; 6] = [
    "tableName",
    "rowCount",
    "columnCount",
    "columns",
    "rowCountExactness",
    "sampleSize",
];

/// The statistics the `exactness` of a column marks.
const COLUMN_STATISTICS: [&str; 6] = [
    "nullCount",
    "distinctCount",
    "min",
    "max",
    "avg",
    "topValues",
];

/// Every field of an observation.
const OBSERVATION_FIELDS: [&str; 5] = ["schema", "table", "column", "kind", "reason"];

/// The four signals of a relationship.
const SIGNALS: [&str; 4] = [
    "valueOverlap",
    "nameSimilarity",
    "typeMatch",
    "cardinalityShape",
];

/// The foreign keys the fixture declares, with their constraint names.
const DECLARED: [(&str, &str); 5] = [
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
];

/// The referencing column of the schema `ledger` that has no constraint.
const UNDECLARED: &str = "statements.account_id->accounts.id";

/// The milliseconds since the Unix epoch now.
fn now_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// Runs a `profile` or `discover` command that must succeed without writing to
/// stderr, and returns its output with the one JSON document of its stdout,
/// which must end with its only newline.
fn json_run(args: &[&str], pgpassword: Option<&str>) -> (Output, Value) {
    let output = noetaxis(args, pgpassword);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    let stdout = text(&output.stdout);
    assert!(stdout.ends_with("}\n"), "{args:?}: {stdout}");
    assert_eq!(stdout.matches('\n').count(), 1, "{args:?}: {stdout}");
    let document = serde_json::from_str(&stdout).unwrap();
    (output, document)
}

/// Asserts that the object `value` has exactly the keys `expected`.
fn assert_keys(value: &Value, expected: &[&str]) {
    let keys: BTreeSet<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(keys, expected, "{value}");
}

/// Asserts that every observation of `document` has its fields, and returns
/// those of `kind` as their schema, table and column.
fn observations(document: &Value, kind: &str) -> Vec<(String, String, Option<String>)> {
    let observations = document["observations"].as_array().unwrap();
    for observation in observations {
        assert_keys(observation, &OBSERVATION_FIELDS);
        assert!(observation["reason"].is_string(), "{observation}");
    }
    observations
        .iter()
        .filter(|observation| observation["kind"] == kind)
        .map(|observation| {
            (
                observation["schema"].as_str().unwrap().to_string(),
                observation["table"].as_str().unwrap().to_string(),
                observation["column"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// Asserts that `document` reports `ledger.payroll` as the one table the role
/// may not read, with the server's message.
fn assert_payroll_unreadable(document: &Value) {
    assert_eq!(
        observations(document, "permission-denied"),
        [("ledger".to_string(), "payroll".to_string(), None)],
        "{document}"
    );
    let reason = document["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|observation| observation["kind"] == "permission-denied")
        .unwrap()["reason"]
        .as_str()
        .unwrap();
    assert!(
        reason.contains("permission denied for table payroll") && reason.contains("42501"),
        "{reason}"
    );
}

/// Asserts that every table and column of the profile `document` carries its
/// exactness, and returns its tables by bare name.
fn profiled_tables(document: &Value) -> Vec<(String, &Value)> {
    assert_keys(document, &["tables", "observations"]);
    document["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| {
            assert_keys(table, &TABLE_FIELDS);
            for column in table["columns"].as_array().unwrap() {
                assert_keys(&column["exactness"], &COLUMN_STATISTICS);
            }
            (table["tableName"].as_str().unwrap().to_string(), table)
        })
        .collect()
}

/// The table `name` of `tables`.
fn profiled<'a>(tables: &[(String, &'a Value)], name: &str) -> &'a Value {
    tables
        .iter()
        .find(|(found, _)| found == name)
        .map(|(_, table)| *table)
        .unwrap_or_else(|| panic!("no table {name}"))
}

/// Asserts that `table` was read whole: its row count and every statistic
/// exact, and no sample size.
fn assert_exact(table: &Value) {
    assert_eq!(table["rowCountExactness"], "exact", "{table}");
    assert_eq!(table["sampleSize"], Value::Null, "{table}");
    for column in table["columns"].as_array().unwrap() {
        for statistic in COLUMN_STATISTICS {
            assert_eq!(column["exactness"][statistic], "exact", "{column}");
        }
    }
}

/// Asserts that every relationship of the discover `document` has every
/// field, that all share one `observedAt` taken between `before` and `after`,
/// and that no column pair is reported twice, under both kinds or in both
/// directions; returns the relationships.
fn discovered(document: &Value, before: u64, after: u64) -> &[Value] {
    assert_keys(document, &["relationships", "observations"]);
    let relationships = document["relationships"].as_array().unwrap();
    assert!(!relationships.is_empty(), "{document}");
    let mut pairs = BTreeSet::new();
    for relationship in relationships {
        assert_keys(relationship, &RELATIONSHIP_FIELDS);
        assert_keys(&relationship["signals"], &SIGNALS);
        assert_keys(&relationship["provenance"], &["source", "constraint"]);
        let observed_at = relationship["observedAt"].as_u64().unwrap();
        assert!(
            (before..=after).contains(&observed_at),
            "{before} {observed_at} {after}"
        );
        assert_eq!(
            relationship["observedAt"], relationships[0]["observedAt"],
            "{relationship}"
        );
        assert!(
            ["declared", "inferred"].contains(&relationship["kind"].as_str().unwrap()),
            "{relationship}"
        );
        let endpoint = |side: &str| {
            format!(
                "{}.{}",
                relationship[side]["table"].as_str().unwrap(),
                relationship[side]["column"].as_str().unwrap()
            )
        };
        let (from, to) = (endpoint("from"), endpoint("to"));
        assert_eq!(relationship["key"], format!("{from}->{to}"));
        let pair = if from <= to { (from, to) } else { (to, from) };
        assert!(pairs.insert(pair), "a pair is reported twice: {document}");
    }
    relationships
}

/// The relationship with `key` of `relationships`.
fn relationship<'a>(relationships: &'a [Value], key: &str) -> &'a Value {
    relationships
        .iter()
        .find(|relationship| relationship["key"] == key)
        .unwrap_or_else(|| panic!("no relationship {key}: {relationships:?}"))
}

/// Asserts that the declared foreign keys of the fixture are reported as
/// declared with their constraint names, and the undeclared
/// `statements.account_id` as inferred.
fn assert_declared_and_inferred(relationships: &[Value]) {
    for (key, constraint) in DECLARED {
        let declared = relationship(relationships, key);
        assert_eq!(declared["kind"], "declared", "{declared}");
        assert_eq!(
            declared["provenance"],
            json!({"source": "constraint", "constraint": constraint}),
            "{declared}"
        );
        assert_eq!(declared["confidence"], 100, "{declared}");
        assert_eq!(declared["cardinality"], "many-to-one", "{declared}");
    }
    let inferred = relationship(relationships, UNDECLARED);
    assert_eq!(inferred["kind"], "inferred", "{inferred}");
    assert_eq!(
        inferred["provenance"],
        json!({"source": "inference", "constraint": null}),
        "{inferred}"
    );
    assert_eq!(inferred["cardinality"], "many-to-one", "{inferred}");
    assert!(inferred["confidence"].as_u64().unwrap() >= 50, "{inferred}");
    for relationship in relationships {
        if relationship["kind"] == "inferred" {
            assert_ne!(relationship["provenance"]["source"], "constraint");
        } else {
            assert_eq!(relationship["provenance"]["source"], "constraint");
        }
    }
}

#[test]
fn profile_and_discover_print_the_fixture_with_exactness_and_relationship_kinds() {
    let Some(server) = server() else { return };
    let with_password = server.admin().build();
    let without_password = Url {
        password: None,
        ..server.admin()
    }
    .build();
    for (url, pgpassword) in [
        (with_password.as_str(), None),
        (without_password.as_str(), Some(server.password.as_str())),
    ] {
        let case = format!("profile, PGPASSWORD set: {}", pgpassword.is_some());
        let (output, document) = json_run(&["profile", url], pgpassword);
        assert_no_password(&output, &server.password, &case);
        let tables = profiled_tables(&document);
        let names: BTreeSet<&str> = tables.iter().map(|(name, _)| name.as_str()).collect();
        let expected: BTreeSet<&str> = [
            "events",
            "type_samples",
            "accounts",
            "payroll",
            "statements",
            "transfers",
            "OrderItems",
            "audit_log",
            "customer_orders",
            "customers",
            "orders",
            "products",
        ]
        .into_iter()
        .collect();
        assert_eq!(names, expected, "{case}");
        for (_, table) in &tables {
            assert_exact(table);
        }
        assert_eq!(profiled(&tables, "events")["rowCount"], 2500, "{case}");
        assert_eq!(profiled(&tables, "payroll")["rowCount"], 2, "{case}");
        // `json` has no equality operator: its column is the one observation.
        assert_eq!(
            observations(&document, "column-skipped"),
            [(
                "analytics".to_string(),
                "type_samples".to_string(),
                Some("doc".to_string())
            )],
            "{case}"
        );
        assert_eq!(document["observations"].as_array().unwrap().len(), 1);

        let case = format!("discover, PGPASSWORD set: {}", pgpassword.is_some());
        let before = now_millis();
        let (output, document) = json_run(&["discover", url], pgpassword);
        let after = now_millis();
        assert_no_password(&output, &server.password, &case);
        let relationships = discovered(&document, before, after);
        assert_declared_and_inferred(relationships);
        assert!(
            observations(&document, "permission-denied").is_empty(),
            "{case}: {document}"
        );
    }
}

#[test]
fn the_reader_gets_an_observation_for_the_unreadable_table_and_never_the_password() {
    let Some(server) = server() else { return };
    for source in password_sources(server, READER_PASSWORD) {
        let url = source.url.as_str();
        let pgpassword = source.pgpassword.as_deref();

        let case = format!("profile with the password in {}", source.case);
        let (output, document) = json_run(&["profile", url], pgpassword);
        assert_no_password(&output, READER_PASSWORD, &case);
        assert_payroll_unreadable(&document);
        let tables = profiled_tables(&document);
        assert_eq!(tables.len(), 11, "{case}");
        assert!(tables.iter().all(|(name, _)| name != "payroll"), "{case}");
        for (_, table) in &tables {
            assert_exact(table);
        }
        for (name, rows) in [("accounts", 4), ("transfers", 5), ("statements", 4)] {
            let table = profiled(&tables, name);
            assert_eq!(table["rowCount"], rows, "{case}: {name}");
            assert_eq!(
                table["columnCount"],
                table["columns"].as_array().unwrap().len(),
                "{case}: {name}"
            );
        }

        let case = format!("discover with the password in {}", source.case);
        let before = now_millis();
        let (output, document) = json_run(&["discover", url], pgpassword);
        let after = now_millis();
        assert_no_password(&output, READER_PASSWORD, &case);
        assert_payroll_unreadable(&document);
        let relationships = discovered(&document, before, after);
        assert_declared_and_inferred(relationships);
        for relationship in relationships {
            for side in ["from", "to"] {
                assert_ne!(relationship[side]["table"], "payroll", "{case}");
            }
        }
    }
}

#[test]
fn a_row_budget_below_the_events_table_profiles_it_on_a_sample() {
    let Some(server) = server() else { return };
    let url = server.reader().build();

    let (output, document) = json_run(&["profile", "--row-budget", "100", &url], None);
    assert_no_password(&output, READER_PASSWORD, "profile --row-budget 100");
    assert_payroll_unreadable(&document);
    let tables = profiled_tables(&document);
    let events = profiled(&tables, "events");
    assert_eq!(events["rowCountExactness"], "estimated", "{events}");
    assert!(events["rowCount"].as_u64().unwrap() > 100, "{events}");
    let sample = events["sampleSize"].as_u64().unwrap();
    assert!((1..=100).contains(&sample), "{events}");
    let columns = events["columns"].as_array().unwrap();
    assert_eq!(columns.len(), 4, "{events}");
    for column in columns {
        for statistic in COLUMN_STATISTICS {
            assert_eq!(column["exactness"][statistic], "sampled", "{column}");
        }
        assert!(
            column["nullCount"].as_u64().unwrap() <= sample
                && column["distinctCount"].as_u64().unwrap() <= sample,
            "{column}"
        );
    }
    // Every other table is within the budget and read whole.
    for (name, table) in &tables {
        if name != "events" {
            assert_exact(table);
        }
    }

    let before = now_millis();
    let (output, document) = json_run(&["discover", "--row-budget", "100", &url], None);
    let after = now_millis();
    assert_no_password(&output, READER_PASSWORD, "discover --row-budget 100");
    assert_declared_and_inferred(discovered(&document, before, after));
}

/// A new, empty directory of its own under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("postgres-cli")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Checks that `bytes`, the content of `what`, hold `password` in no form of
/// [`leaks`], nor the fixture's superuser password, searching the raw bytes.
fn assert_bytes_hold_no_password(bytes: &[u8], password: &str, what: &str) {
    for leak in leaks(password)
        .iter()
        .map(String::as_str)
        .chain([SUPERUSER_PASSWORD_FRAGMENT])
    {
        let leak = leak.as_bytes();
        assert!(
            !bytes.windows(leak.len()).any(|window| window == leak),
            "{what} holds {:?}",
            String::from_utf8_lossy(leak)
        );
    }
}

#[test]
fn graph_artifacts_of_a_postgres_source_never_hold_the_password() {
    let Some(server) = server() else { return };
    for source in password_sources(server, READER_PASSWORD) {
        let url = source.url.as_str();
        let pgpassword = source.pgpassword.as_deref();
        let dir = scratch(&format!("graph-artifacts-{}", source.case));
        let graph = dir.join("g.db");
        let graph_arg = graph.to_str().unwrap();

        let mut stdouts = Vec::new();
        for args in [
            vec!["discover", url, "--graph", graph_arg],
            vec!["graph", "show", "--graph", graph_arg],
            vec!["graph", "export", "--graph", graph_arg],
        ] {
            let case = format!("{} {:?}", source.case, &args[..2]);
            let output = noetaxis(&args, pgpassword);
            assert_eq!(
                output.status.code(),
                Some(0),
                "{case}: {}",
                text(&output.stderr)
            );
            assert_no_password(&output, READER_PASSWORD, &case);
            stdouts.push(text(&output.stdout));
        }

        // The graph holds what discovery found, so the checks below are not
        // made on an empty file.
        assert!(graph.is_file(), "{}: no graph file", source.case);
        let shown: Value = serde_json::from_str(&stdouts[1]).unwrap();
        assert!(
            !shown["relationships"].as_array().unwrap().is_empty(),
            "{}: {shown}",
            source.case
        );
        let exported = &stdouts[2];
        assert!(!exported.trim().is_empty(), "{}: empty export", source.case);
        assert_bytes_hold_no_password(
            exported.as_bytes(),
            READER_PASSWORD,
            &format!("{}: the export", source.case),
        );

        let mut stored = Vec::new();
        for name in ["g.db", "g.db-wal", "g.db-shm"] {
            let path = dir.join(name);
            if path.exists() {
                let bytes = fs::read(&path).unwrap();
                assert_bytes_hold_no_password(
                    &bytes,
                    READER_PASSWORD,
                    &format!("{}: {name}", source.case),
                );
                stored.extend(bytes);
            }
        }
        // The search sees the text the graph stores: a table discovery found.
        assert!(
            stored.windows(9).any(|window| window == b"customers"),
            "{}: the graph files hold no table name",
            source.case
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
