//! `noetaxis model <PATH>...` run as a real process from the repository root,
//! with relative paths, against the committed evaluation datasets: the derived
//! entities, measures and associations, byte-identical output across runs, the
//! glossary merged after the model is built, a rejected relationship removed
//! before it, malformed curation files, the limit statuses and the row budget.
//!
//! The datasets are only ever read; every file these tests write, and every path
//! that does not exist, lives under `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The committed glossary of the hard evaluation dataset.
const HARD_GLOSSARY: &str = "evals/glossary-hard.json";

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .current_dir(ROOT)
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout of a command that must succeed without writing to stderr.
fn success(args: &[&str]) -> String {
    let output = noetaxis(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout)
}

/// The stderr of a command that must fail with `code`, printing nothing on
/// stdout and exactly one `error:` line.
fn failure(args: &[&str], code: i32) -> String {
    let output = noetaxis(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
    assert!(
        output.stdout.is_empty(),
        "{args:?}: {}",
        text(&output.stdout)
    );
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    stderr
}

/// The data files of `dir`, relative to the root, sorted by file name.
fn dataset(dir: &str) -> Vec<String> {
    let mut files: Vec<String> = fs::read_dir(Path::new(ROOT).join(dir))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".csv"))
        .map(|name| format!("{dir}/{name}"))
        .collect();
    files.sort();
    files
}

/// `model` followed by `files` and then `extra`.
fn model_args<'a>(files: &'a [String], extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["model"];
    args.extend(files.iter().map(String::as_str));
    args.extend_from_slice(extra);
    args
}

/// The entities of `output`, which must be one JSON document and one newline.
fn entities(output: &str) -> Vec<Value> {
    assert!(output.ends_with("}\n"), "{output}");
    assert_eq!(output.matches('\n').count(), 1, "{output}");
    let document: Value = serde_json::from_str(output).unwrap();
    let keys: Vec<&String> = document.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["entities"], "{output}");
    document["entities"].as_array().unwrap().clone()
}

/// The entity of `entities` on `table`.
fn entity<'a>(entities: &'a [Value], table: &str) -> &'a Value {
    entities
        .iter()
        .find(|entity| entity["table"] == table)
        .unwrap_or_else(|| panic!("no entity on {table}"))
}

/// The `name` of every item of `entity[field]`.
fn names(entity: &Value, field: &str) -> Vec<String> {
    entity[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect()
}

/// The strings of `value`, an array of strings.
fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect()
}

/// A scratch file `name` of `contents` under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str, contents: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-model");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn model_derives_entities_measures_and_associations() {
    let files = dataset("evals/dataset");
    let output = success(&model_args(&files, &[]));
    assert!(!output.contains("generatedAt"), "{output}");
    let entities = entities(&output);

    // One entity per table, in argument order.
    let tables: Vec<&str> = entities
        .iter()
        .map(|entity| entity["table"].as_str().unwrap())
        .collect();
    let stems: Vec<&str> = files
        .iter()
        .map(|file| {
            Path::new(file)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap()
        })
        .collect();
    assert_eq!(tables, stems);

    let customer = entity(&entities, "customers");
    assert_eq!(customer["name"], "Customer");
    // Keys are in the documented order, and an entity without a description
    // has no description key.
    assert!(
        output.contains(concat!(
            r#"{"name":"Customer","table":"customers","synonyms":["customers","customer"],"#,
            r#""dimensions":[{"name":"plan","column":"plan","kind":"categorical","values":"#
        )),
        "{output}"
    );
    assert!(
        output.contains(r#"],"measures":[{"name":"customers_count","agg":"count","grain":"customers"}],"belongsTo":[],"hasMany":"#),
        "{output}"
    );
    assert!(names(customer, "dimensions").contains(&"plan".to_string()));
    let measures = customer["measures"].as_array().unwrap();
    assert_eq!(measures[0]["name"], "customers_count");
    assert_eq!(measures[0]["agg"], "count");
    assert_eq!(measures[0]["grain"], "customers");
    assert!(measures[0].get("column").is_none(), "{customer}");
    let mut has_many = strings(&customer["hasMany"]);
    has_many.sort();
    assert_eq!(has_many, ["Order", "SupportTicket"]);

    let item = entity(&entities, "order_items");
    assert_eq!(item["name"], "OrderItem");
    assert_eq!(
        names(item, "measures"),
        ["order_items_count", "sum_quantity"]
    );
    let quantity = &item["measures"][1];
    assert_eq!(quantity["agg"], "sum");
    assert_eq!(quantity["column"], "quantity");
    assert_eq!(quantity["grain"], "order_items");
    let mut belongs_to = strings(&item["belongsTo"]);
    belongs_to.sort();
    assert_eq!(belongs_to, ["Order", "Product"]);

    let order = entity(&entities, "orders");
    let mut belongs_to = strings(&order["belongsTo"]);
    belongs_to.sort();
    assert_eq!(belongs_to, ["Customer", "Region"]);
    assert_eq!(strings(&order["hasMany"]), ["OrderItem"]);

    for entity in &entities {
        for dimension in entity["dimensions"].as_array().unwrap() {
            let kind = dimension["kind"].as_str().unwrap();
            assert!(kind == "categorical" || kind == "time", "{dimension}");
            assert_eq!(
                dimension.get("grain").is_some(),
                kind == "time",
                "{dimension}"
            );
        }
    }
}

#[test]
fn model_prints_the_same_bytes_on_every_run() {
    let files = dataset("evals/dataset");
    let args = model_args(&files, &[]);
    assert_eq!(success(&args), success(&args));

    let hard = dataset("evals/dataset-hard");
    let args = model_args(&hard, &["--glossary", HARD_GLOSSARY]);
    assert_eq!(success(&args), success(&args));
}

/// AC-7: the glossary adds descriptions and synonyms the model without it does
/// not have.
#[test]
fn the_glossary_adds_descriptions_and_synonyms() {
    let files = dataset("evals/dataset-hard");
    let bare = success(&model_args(&files, &[]));
    let curated = success(&model_args(&files, &["--glossary", HARD_GLOSSARY]));
    assert!(!bare.contains("\"description\""), "{bare}");
    assert!(curated.contains("\"description\""), "{curated}");

    let curated_text = curated;
    let bare = entities(&bare);
    let curated = entities(&curated_text);
    assert_eq!(bare.len(), curated.len());
    let net_amt = |entities: &[Value]| {
        entity(entities, "inv")["measures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|measure| measure["column"] == "net_amt")
            .cloned()
            .unwrap()
    };
    let before = net_amt(&bare);
    let after = net_amt(&curated);
    assert!(before.get("synonyms").is_none(), "{before}");
    assert!(before.get("description").is_none(), "{before}");
    assert!(
        strings(&after["synonyms"]).contains(&"revenue".to_string()),
        "{after}"
    );
    assert!(after["description"].is_string(), "{after}");
    let name = after["name"].as_str().unwrap();
    let prefix =
        format!(r#"{{"name":"{name}","agg":"sum","column":"net_amt","grain":"inv","description":"#);
    assert!(curated_text.contains(&prefix), "{curated_text}");
    assert!(curated_text.contains(r#"","synonyms":["#), "{curated_text}");

    let customer = entity(&curated, "cust_master");
    assert!(customer["description"].is_string(), "{customer}");
    assert!(
        strings(&customer["synonyms"]).len()
            > strings(&entity(&bare, "cust_master")["synonyms"]).len(),
        "{customer}"
    );
}

/// AC-7: a verdicts file that rejects one relationship `noetaxis discover`
/// prints removes its association from the model.
#[test]
fn a_rejected_relationship_removes_its_association() {
    let files = dataset("evals/dataset");
    let mut discover = vec!["discover"];
    discover.extend(files.iter().map(String::as_str));
    let relationships: Value = serde_json::from_str(&success(&discover)).unwrap();
    let rejected = relationships["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|relationship| relationship["key"] == "support_tickets.customer_id->customers.id")
        .unwrap();
    let key = rejected["key"].as_str().unwrap();

    let before = entities(&success(&model_args(&files, &[])));
    assert!(
        strings(&entity(&before, "support_tickets")["belongsTo"]).contains(&"Customer".to_string())
    );
    assert!(
        strings(&entity(&before, "customers")["hasMany"]).contains(&"SupportTicket".to_string())
    );

    let verdicts = scratch(
        "reject-tickets.json",
        &format!(r#"{{"verdicts": {{"{key}": "rejected"}}}}"#),
    );
    let after = entities(&success(&model_args(
        &files,
        &["--verdicts", verdicts.to_str().unwrap()],
    )));
    assert!(strings(&entity(&after, "support_tickets")["belongsTo"]).is_empty());
    assert!(
        !strings(&entity(&after, "customers")["hasMany"]).contains(&"SupportTicket".to_string())
    );
    // Every other association stays.
    assert_eq!(
        strings(&entity(&after, "orders")["belongsTo"]),
        strings(&entity(&before, "orders")["belongsTo"])
    );
}

#[test]
fn a_malformed_curation_file_is_one_error_naming_the_file() {
    let files = dataset("evals/dataset");
    let glossary = scratch("malformed-glossary.json", "{\"entries\": 3}");
    let stderr = failure(
        &model_args(&files, &["--glossary", glossary.to_str().unwrap()]),
        1,
    );
    assert!(stderr.contains(glossary.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("$.entries"), "{stderr}");

    let verdicts = scratch("malformed-verdicts.json", "{\"verdicts\": [}");
    let stderr = failure(
        &model_args(&files, &["--verdicts", verdicts.to_str().unwrap()]),
        1,
    );
    assert!(stderr.contains(verdicts.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("invalid JSON"), "{stderr}");

    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-model/missing.json");
    let stderr = failure(
        &model_args(&files, &["--glossary", missing.to_str().unwrap()]),
        1,
    );
    assert!(stderr.contains(missing.to_str().unwrap()), "{stderr}");
    assert!(!missing.exists());
}

/// An override that names no table of the sources is one error line that
/// starts with the verdicts file and the JSON path at fault, for each command
/// that takes `--verdicts`.
#[test]
fn an_override_on_an_unknown_table_is_one_error_naming_the_file() {
    let files = dataset("evals/dataset");
    let verdicts = scratch(
        "unknown-table-verdicts.json",
        r#"{"overrides": [{"from": {"table": "nope", "column": "customer_id"},
            "to": {"table": "customers", "column": "id"},
            "confidence": 80, "cardinality": "many-to-one",
            "signals": {"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1, "cardinalityShape": 1}}]}"#,
    );
    let path = verdicts.to_str().unwrap();
    let expected = format!(
        "error: {path}: $.overrides[0].from.table: no table of the source is named `nope`\n"
    );
    for command in [
        vec!["model"],
        vec!["resolve", "--term", "revenue"],
        vec!["metric", "--metric", "orders_count"],
    ] {
        let mut args = command.clone();
        args.extend(files.iter().map(String::as_str));
        args.extend_from_slice(&["--verdicts", path]);
        let stderr = failure(&args, 1);
        assert_eq!(stderr, expected, "{command:?}");
    }
}

#[test]
fn a_curation_file_is_read_before_any_source_is_opened() {
    let glossary = scratch("unread-glossary.json", "not json");
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-model/missing.csv");
    let stderr = failure(
        &[
            "model",
            "--glossary",
            glossary.to_str().unwrap(),
            missing.to_str().unwrap(),
        ],
        1,
    );
    assert!(stderr.contains(glossary.to_str().unwrap()), "{stderr}");
    assert!(!missing.exists());
}

/// A CSV file of several million rows under `CARGO_TARGET_TMPDIR`, written once
/// and kept, so that no statement over it can finish within 1 ms.
fn large_csv() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-model");
    let path = dir.join("big.csv");
    if path.exists() {
        return path;
    }
    fs::create_dir_all(&dir).unwrap();
    let partial = dir.join(format!("big.{}.partial", std::process::id()));
    let mut out = BufWriter::new(fs::File::create(&partial).unwrap());
    writeln!(out, "id,user_id,label").unwrap();
    for id in 0..3_000_000u32 {
        writeln!(out, "{id},{},l{}", id % 997, id % 13).unwrap();
    }
    out.into_inner().unwrap().sync_all().unwrap();
    fs::rename(&partial, &path).unwrap();
    path
}

/// The flags each semantic command needs besides its paths.
const SEMANTIC_COMMANDS: [(&str, &[&str]); 3] = [
    ("model", &[]),
    ("resolve", &["--term", "label"]),
    ("metric", &["--metric", "big_count"]),
];

#[test]
fn the_row_limit_ends_model_resolve_and_metric_with_status_3() {
    let files = dataset("evals/dataset");
    for (command, flags) in SEMANTIC_COMMANDS {
        let mut args = vec![command, "--max-rows", "1"];
        args.extend_from_slice(flags);
        args.extend(files.iter().map(String::as_str));
        let output = noetaxis(&args);
        let stderr = text(&output.stderr);
        // The five top values of customers.name are more than one row.
        assert_eq!(output.status.code(), Some(3), "{command}: {stderr}");
        assert!(output.stdout.is_empty(), "{command}");
        assert!(
            stderr.starts_with("error: row limit of 1 reached"),
            "{command}: {stderr}"
        );
    }
}

#[test]
fn the_statement_timeout_ends_model_resolve_and_metric_with_status_4() {
    let big = large_csv();
    for (command, flags) in SEMANTIC_COMMANDS {
        let mut args = vec![command, "--statement-timeout-ms", "1"];
        args.extend_from_slice(flags);
        args.push(big.to_str().unwrap());
        let stderr = failure(&args, 4);
        assert_eq!(
            stderr, "error: statement timeout of 1 ms exceeded\n",
            "{command}"
        );
    }
}

#[test]
fn model_resolve_and_metric_take_the_row_budget() {
    let files = dataset("evals/dataset");
    for (command, flags) in [
        ("model", &[][..]),
        ("resolve", &["--term", "customers"]),
        ("metric", &["--metric", "customers_count"]),
    ] {
        let mut args = vec![command];
        args.extend_from_slice(flags);
        args.extend(files.iter().map(String::as_str));
        let default = success(&args);

        // The default budget, given explicitly, changes nothing.
        let mut explicit = vec![command, "--row-budget", "1000000"];
        explicit.extend_from_slice(&args[1..]);
        assert_eq!(success(&explicit), default, "{command}");

        // An invalid budget is a usage error, before any source is opened.
        for value in ["0", "many"] {
            let mut invalid = vec![command, "--row-budget", value];
            invalid.extend_from_slice(&args[1..]);
            let output = noetaxis(&invalid);
            let stderr = text(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{command} {value}: {stderr}");
            assert!(output.stdout.is_empty(), "{command} {value}");
            assert!(
                stderr.contains("--row-budget"),
                "{command} {value}: {stderr}"
            );
        }

        let help = success(&[command, "--help"]);
        assert!(help.contains("--row-budget <ROWS>"), "{command}: {help}");
    }
}

#[test]
fn model_without_a_path_is_a_usage_error() {
    let output = noetaxis(&["model"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("<PATH>"));
}
