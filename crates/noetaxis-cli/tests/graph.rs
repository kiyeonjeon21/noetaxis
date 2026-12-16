//! `noetaxis discover --graph`, `noetaxis graph show`, `graph accept` and
//! `graph reject` run as real processes from the repository root.
//!
//! The datasets are only ever read: every graph file, and every copy of a CSV
//! file a test changes, lives in a directory of its own under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use noetaxis_core::graph::GRAPH_SCHEMA_VERSION;
use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The relationship the end-to-end flow accepts.
const ACCEPTED: &str = "inv.acct_id->acct.id";

/// The relationship the end-to-end flow rejects.
const REJECTED: &str = "inv_staging.acct_id->acct.id";

fn noetaxis_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn noetaxis(args: &[&str]) -> Output {
    noetaxis_in(Path::new(ROOT), args)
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

/// The one `error:` line of a command that must fail with status 1 and
/// nothing on stdout.
fn failure(args: &[&str]) -> String {
    let output = noetaxis(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(
        output.stdout.is_empty(),
        "{args:?}: {}",
        text(&output.stdout)
    );
    assert!(stderr.starts_with("error: "), "{args:?}: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
    stderr
}

/// A fresh, empty directory named `name` under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("graph-cli")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn path_arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The CSV files of `evals/dataset-hard`, relative to the repository root, in
/// ascending file-name order.
fn dataset_hard() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(Path::new(ROOT).join("evals/dataset-hard"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".csv"))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| format!("evals/dataset-hard/{name}"))
        .collect()
}

/// The arguments of `discover` on `sources`, recording into `graph` when
/// given.
fn discover_args<'a>(sources: &'a [String], graph: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec!["discover"];
    args.extend(sources.iter().map(String::as_str));
    if let Some(graph) = graph {
        args.extend(["--graph", graph]);
    }
    args
}

/// The stdout of `graph show` on `graph`, which must succeed.
fn show(graph: &str) -> String {
    let output = success(&["graph", "show", "--graph", graph]);
    assert!(output.ends_with('\n'), "{output}");
    assert_eq!(output.lines().count(), 1, "{output}");
    output
}

/// The relationship of the show document `document` with `key`.
fn relationship<'a>(document: &'a Value, key: &str) -> &'a Value {
    document["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|relationship| relationship["key"] == key)
        .unwrap_or_else(|| panic!("no relationship {key} in {document}"))
}

/// The entity of the show document `document` named `name`.
fn entity<'a>(document: &'a Value, name: &str) -> &'a Value {
    document["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entity| entity["name"] == name)
        .unwrap_or_else(|| panic!("no entity {name} in {document}"))
}

/// The discover document `output` with every `observedAt` removed.
fn without_observed_at(output: &str) -> Value {
    let mut document: Value = serde_json::from_str(output).unwrap();
    for relationship in document["relationships"].as_array_mut().unwrap() {
        relationship.as_object_mut().unwrap().remove("observedAt");
    }
    document
}

/// Every object key of the JSON text `json`, in the order written: a string
/// is a key when the next character that is not white space is a colon.
fn key_order(json: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut string = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => string.extend(chars.next()),
                '"' => break,
                c => string.push(c),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek() == Some(&':') {
            keys.push(string);
        }
    }
    keys
}

/// The keys the show document `document` must have, in the documented order.
fn documented_keys(document: &Value) -> Vec<String> {
    let mut keys = vec![
        "schemaVersion",
        "source",
        "revision",
        "observedAt",
        "relationships",
    ];
    for relationship in document["relationships"].as_array().unwrap() {
        keys.extend(["key", "from", "table", "column", "to", "table", "column"]);
        keys.extend([
            "status",
            "decision",
            "decidedBy",
            "decidedAt",
            "confidence",
            "cardinality",
            "kind",
            "stale",
            "conflicts",
        ]);
        for _ in relationship["conflicts"].as_array().unwrap() {
            keys.extend(["reason", "revision"]);
        }
    }
    keys.push("entities");
    for _ in document["entities"].as_array().unwrap() {
        keys.extend([
            "name",
            "table",
            "status",
            "confidence",
            "belongsTo",
            "hasMany",
            "hasOne",
        ]);
    }
    keys.into_iter().map(String::from).collect()
}

#[test]
fn recorded_decisions_survive_a_second_recording_run_on_the_hard_dataset() {
    let dir = scratch("end-to-end");
    let graph = dir.join("graph.db");
    let graph = path_arg(&graph);
    let sources = dataset_hard();

    // The first recording run prints the document `discover` prints without
    // --graph, apart from observedAt.
    let plain = success(&discover_args(&sources, None));
    let recorded = success(&discover_args(&sources, Some(graph)));
    assert_eq!(without_observed_at(&recorded), without_observed_at(&plain));
    assert!(recorded.ends_with('\n') && recorded.lines().count() == 1);

    let first: Value = serde_json::from_str(&show(graph)).unwrap();
    assert_eq!(first["revision"], 1);
    assert_eq!(first["schemaVersion"], GRAPH_SCHEMA_VERSION);
    assert_eq!(first["source"], "evals/dataset-hard/acct.csv");
    assert!(
        entity(&first, "Acct")["hasOne"]
            .as_array()
            .unwrap()
            .contains(&Value::from("InvStaging")),
        "{first}"
    );
    let plain = without_observed_at(&plain);
    let discovered: Vec<&str> = plain["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .map(|relationship| relationship["key"].as_str().unwrap())
        .collect();
    assert!(discovered.contains(&ACCEPTED) && discovered.contains(&REJECTED));
    for key in &discovered {
        assert_eq!(relationship(&first, key)["status"], "inferred", "{key}");
    }
    assert_eq!(
        first["relationships"].as_array().unwrap().len(),
        discovered.len()
    );

    assert_eq!(
        success(&["graph", "accept", ACCEPTED, "--graph", graph]),
        format!("{{\"key\":\"{ACCEPTED}\",\"status\":\"approved\",\"decision\":\"accepted\"}}\n")
    );
    assert_eq!(
        success(&["graph", "reject", REJECTED, "--graph", graph]),
        format!("{{\"key\":\"{REJECTED}\",\"status\":\"approved\",\"decision\":\"rejected\"}}\n")
    );
    let decided: Value = serde_json::from_str(&show(graph)).unwrap();

    success(&discover_args(&sources, Some(graph)));
    let output = show(graph);
    assert_eq!(show(graph), output, "show prints the same bytes twice");
    let document: Value = serde_json::from_str(&output).unwrap();

    assert_eq!(key_order(&output), documented_keys(&document));
    assert_eq!(document["revision"], 2);
    assert!(document["observedAt"].as_i64().unwrap() > 0);

    for (key, verdict) in [(ACCEPTED, "accepted"), (REJECTED, "rejected")] {
        let found = relationship(&document, key);
        assert_eq!(found["status"], "approved", "{found}");
        assert_eq!(found["decision"], verdict, "{found}");
        assert_eq!(found["decidedBy"], "cli", "{found}");
        assert!(found["decidedAt"].as_i64().unwrap() > 0, "{found}");
        assert_eq!(found["stale"], false, "{found}");
        assert_eq!(found["conflicts"], Value::Array(Vec::new()), "{found}");
        // The decision is the one recorded before the second run.
        assert_eq!(found, relationship(&decided, key));
    }
    let relationships = document["relationships"].as_array().unwrap();
    assert_eq!(relationships.len(), discovered.len());
    for found in relationships {
        if found["key"] != ACCEPTED && found["key"] != REJECTED {
            assert_eq!(found["status"], "inferred", "{found}");
            assert_eq!(found["decision"], Value::Null, "{found}");
            assert_eq!(found["decidedBy"], Value::Null, "{found}");
            assert_eq!(found["decidedAt"], Value::Null, "{found}");
            assert_eq!(found["kind"], "inferred", "{found}");
        }
    }
    // Confidence descending, then key ascending.
    let order: Vec<(i64, &str)> = relationships
        .iter()
        .map(|found| {
            (
                -found["confidence"].as_i64().unwrap(),
                found["key"].as_str().unwrap(),
            )
        })
        .collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);

    // The rejected relationship no longer gives Acct an InvStaging; the
    // accepted one still gives Acct its many Inv.
    let acct = entity(&document, "Acct");
    assert_eq!(acct["table"], "acct");
    assert_eq!(acct["status"], "inferred");
    assert_eq!(acct["confidence"], Value::Null);
    assert!(
        !acct["hasOne"]
            .as_array()
            .unwrap()
            .contains(&Value::from("InvStaging")),
        "{acct}"
    );
    assert!(
        acct["hasMany"]
            .as_array()
            .unwrap()
            .contains(&Value::from("Inv")),
        "{acct}"
    );
    assert_eq!(
        entity(&document, "InvStaging")["belongsTo"],
        Value::Array(Vec::new())
    );
    let names: Vec<&str> = document["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entity| entity["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Acct",
            "CustMaster",
            "Inv",
            "InvLine",
            "InvStaging",
            "Pay",
            "PlanRef",
            "Prod",
            "ProdCat",
            "Region",
            "Tkt"
        ]
    );

    // The graph file is in WAL mode: the file format bytes at offsets 18 and
    // 19 are both 2.
    let bytes = fs::read(graph).unwrap();
    assert_eq!(bytes.get(18..20), Some(&[2u8, 2][..]));
}

#[test]
fn a_removed_column_is_a_conflict_and_the_accepted_relationship_stays_stale() {
    let dir = scratch("conflict");
    let users = dir.join("users.csv");
    let payments = dir.join("payments.csv");
    fs::copy(Path::new(ROOT).join("fixtures/data/users.csv"), &users).unwrap();
    fs::copy(
        Path::new(ROOT).join("fixtures/data/payments.csv"),
        &payments,
    )
    .unwrap();
    let graph = dir.join("graph.db");
    let graph = path_arg(&graph);
    let key = "payments.user_id->users.id";
    let record = [
        "discover",
        path_arg(&users),
        path_arg(&payments),
        "--graph",
        graph,
    ];

    let first = without_observed_at(&success(&record));
    relationship(&first, key);
    success(&["graph", "accept", key, "--graph", graph]);

    // payments loses its user_id column.
    let original = fs::read_to_string(&payments).unwrap();
    assert!(original.starts_with("id,user_id,amount\n"), "{original}");
    let changed: String = original
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(',').collect();
            format!("{},{}\n", fields[0], fields[2])
        })
        .collect();
    fs::write(&payments, changed).unwrap();

    let output = noetaxis(&record);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, format!("conflict: {key}: endpoint-missing\n"));
    let printed = without_observed_at(&text(&output.stdout));
    assert_eq!(printed["relationships"], Value::Array(Vec::new()));

    let output = show(graph);
    let document: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(key_order(&output), documented_keys(&document));
    assert_eq!(document["revision"], 2);
    let found = relationship(&document, key);
    assert_eq!(found["status"], "approved", "{found}");
    assert_eq!(found["decision"], "accepted", "{found}");
    assert_eq!(found["stale"], true, "{found}");
    assert_eq!(
        found["conflicts"],
        serde_json::json!([{"reason": "endpoint-missing", "revision": 2}]),
        "{found}"
    );
    assert_eq!(
        found["from"],
        serde_json::json!({"table": "payments", "column": "user_id"})
    );
}

#[test]
fn a_graph_path_inside_a_datactx_folder_is_refused_and_nothing_is_created() {
    let dir = scratch("datactx");
    let datactx = dir.join(".datactx");
    fs::create_dir(&datactx).unwrap();
    let graph = datactx.join("graph.db");

    let error = failure(&[
        "discover",
        "evals/dataset-hard/region.csv",
        "--graph",
        path_arg(&graph),
    ]);
    assert!(error.contains(".datactx"), "{error}");
    assert_eq!(fs::read_dir(&datactx).unwrap().count(), 0);

    // A folder that does not exist yet is refused just the same.
    let missing = dir.join("other/.datactx/graph.db");
    failure(&[
        "discover",
        "evals/dataset-hard/region.csv",
        "--graph",
        path_arg(&missing),
    ]);
    assert!(!dir.join("other").exists());
}

#[test]
fn a_key_that_names_no_relationship_is_refused_and_the_graph_is_unchanged() {
    let dir = scratch("unknown-key");
    let graph = dir.join("graph.db");
    let graph = path_arg(&graph);
    success(&[
        "discover",
        "fixtures/data/users.csv",
        "fixtures/data/payments.csv",
        "--graph",
        graph,
    ]);
    let before = show(graph);

    for command in ["accept", "reject"] {
        let error = failure(&["graph", command, "no.such->thing.here", "--graph", graph]);
        assert!(error.contains("no.such->thing.here"), "{error}");
    }
    assert_eq!(show(graph), before);
}

#[test]
fn a_graph_file_of_a_newer_schema_version_is_refused_unchanged() {
    let dir = scratch("newer-version");
    let graph = dir.join("graph.db");
    success(&[
        "discover",
        "fixtures/data/users.csv",
        "--graph",
        path_arg(&graph),
    ]);
    // The user_version of the database header, a big-endian integer at offset
    // 60, is raised past the supported version.
    let newer = GRAPH_SCHEMA_VERSION + 1;
    let mut bytes = fs::read(&graph).unwrap();
    bytes[60..64].copy_from_slice(&newer.to_be_bytes());
    fs::write(&graph, &bytes).unwrap();

    let error = failure(&["graph", "show", "--graph", path_arg(&graph)]);
    assert!(
        error.contains(&format!(
            "schema version {newer}, but this build supports at most version {GRAPH_SCHEMA_VERSION}"
        )),
        "{error}"
    );
    assert_eq!(fs::read(&graph).unwrap(), bytes);
}

#[test]
fn show_and_decisions_on_a_missing_graph_file_create_nothing() {
    let dir = scratch("missing");
    let graph = dir.join("graph.db");
    let graph = path_arg(&graph);
    for args in [
        &["graph", "show", "--graph", graph][..],
        &["graph", "accept", "users.id->accounts.id", "--graph", graph],
        &["graph", "reject", "users.id->accounts.id", "--graph", graph],
    ] {
        let error = failure(args);
        assert!(error.contains("no graph file exists"), "{error}");
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn discover_without_graph_creates_no_file() {
    let dir = scratch("no-graph");
    let root = Path::new(ROOT);
    let users = root.join("fixtures/data/users.csv");
    let payments = root.join("fixtures/data/payments.csv");
    let output = noetaxis_in(&dir, &["discover", path_arg(&users), path_arg(&payments)]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn graph_commands_without_their_arguments_are_usage_errors() {
    for args in [
        &["graph"][..],
        &["graph", "show"],
        &["graph", "accept", "a.b->c.d"],
        &["graph", "accept", "--graph", "graph.db"],
        &["graph", "reject", "--graph", "graph.db"],
        &["graph", "show", "--graph", "graph.db", "--no-such-flag"],
    ] {
        let output = noetaxis(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_of_the_graph_commands_lists_the_output_form_and_exit_statuses() {
    for command in ["show", "accept", "reject"] {
        let help = success(&["graph", command, "--help"]);
        for text in [
            "--graph <FILE>",
            "JSON",
            "Exit status:",
            "\n  0  ",
            "\n  1  An error",
            "\n  2  A usage error",
        ] {
            assert!(
                help.contains(text),
                "graph {command} help lacks {text:?}:\n{help}"
            );
        }
    }
    let show = success(&["graph", "show", "--help"]);
    assert!(show.contains("\"schemaVersion\""), "{show}");
    assert!(show.contains("same bytes"), "{show}");
    for command in ["accept", "reject"] {
        let help = success(&["graph", command, "--help"]);
        assert!(help.contains("<KEY>"), "{help}");
        assert!(help.contains("{\"key\",\"status\",\"decision\"}"), "{help}");
    }

    let discover = success(&["discover", "--help"]);
    for text in [
        "--graph <FILE>",
        "conflict: <key>: <reason>",
        "endpoint-missing",
        "overlap-below-floor",
        "Exit status:",
        "\n  0  ",
        "\n  1  An error",
        "\n  2  A usage error",
        "\n  3  ",
        "\n  4  ",
    ] {
        assert!(
            discover.contains(text),
            "discover help lacks {text:?}:\n{discover}"
        );
    }
    let top = success(&["--help"]);
    assert!(top.contains("graph"), "{top}");
}
