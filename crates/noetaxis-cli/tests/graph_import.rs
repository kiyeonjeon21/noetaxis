//! `noetaxis graph import-datactx`, `graph export` and `graph import` run as
//! real processes from the repository root.
//!
//! Every `.datactx` folder here is written by hand, in the shape the oracle's
//! `inspect` writes for `evals/dataset-hard`, with
//! `inv_staging.acct_id->acct.id` missing from relationships.json as
//! `inspect` drops a rejected relationship; the glossary is a copy of the
//! committed `evals/glossary-hard.json`.
//! The oracle itself is never run here.
//! Every folder, graph file and document lives in a directory of its own
//! under `CARGO_TARGET_TMPDIR`, and committed files are only ever read.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use noetaxis_core::graph::GRAPH_SCHEMA_VERSION;
use noetaxis_core::graph::portable::{PORTABLE_FORMAT, PORTABLE_FORMAT_VERSION};
use serde_json::{Value, json};

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The default source of a folder written by [`dataset_folder`].
const DATASET: &str = "dataset-hard";

const SCHEMA_AT: u64 = 1_797_410_284_216;
const RELATIONSHIPS_AT: u64 = 1_797_410_284_300;
const MODEL_AT: u64 = 1_797_410_284_354;

/// The relationship verdicts.json accepts, listed in relationships.json.
const ACCEPTED: &str = "inv.acct_id->acct.id";
/// The relationship verdicts.json rejects, which relationships.json no
/// longer lists.
const REJECTED: &str = "inv_staging.acct_id->acct.id";
/// The relationship without a verdict.
const UNDECIDED: &str = "acct.cust_id->cust_master.id";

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
    assert_eq!(stderr.matches("error:").count(), 1, "{args:?}: {stderr}");
    stderr
}

/// A fresh, empty directory named `name` under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("graph-import-cli")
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

fn column(name: &str, kind: &str, distinct: u64) -> Value {
    let numeric = kind == "numeric";
    json!({
        "name": name,
        "type": if numeric { "BIGINT" } else { "VARCHAR" },
        "kind": kind,
        "nullCount": 0,
        "nullPercent": 0,
        "distinctCount": distinct,
        "min": if numeric { json!(1) } else { Value::Null },
        "max": if numeric { json!(distinct) } else { Value::Null },
        "avg": if numeric { json!(2.5) } else { Value::Null },
        "topValues": if numeric { json!([]) } else { json!([{"value": "paid", "count": 3}]) },
    })
}

fn table(name: &str, rows: u64, columns: Vec<Value>) -> Value {
    json!({
        "tableName": name,
        "rowCount": rows,
        "columnCount": columns.len(),
        "generatedAt": SCHEMA_AT,
        "columns": columns,
    })
}

fn schema_json() -> Value {
    json!({
        "generatedAt": SCHEMA_AT,
        "tables": [
            table("acct", 4, vec![column("id", "numeric", 4), column("cust_id", "numeric", 3)]),
            table("cust_master", 3, vec![column("id", "numeric", 3), column("is_active", "boolean", 2)]),
            table("inv", 6, vec![
                column("id", "numeric", 6),
                column("acct_id", "numeric", 4),
                column("net_amt", "numeric", 6),
                column("status", "text", 3),
            ]),
            table("inv_staging", 2, vec![column("id", "numeric", 2), column("acct_id", "numeric", 2)]),
        ]
    })
}

fn relationship_json(from: (&str, &str), to: (&str, &str), confidence: u32) -> Value {
    json!({
        "from": {"table": from.0, "column": from.1},
        "to": {"table": to.0, "column": to.1},
        "confidence": confidence,
        "cardinality": "many-to-one",
        "signals": {"valueOverlap": 1, "nameSimilarity": 0.7, "typeMatch": 1, "cardinalityShape": 1}
    })
}

fn relationships_json() -> Value {
    json!({
        "generatedAt": RELATIONSHIPS_AT,
        "relationships": [
            relationship_json(("inv", "acct_id"), ("acct", "id"), 92),
            relationship_json(("acct", "cust_id"), ("cust_master", "id"), 88),
        ]
    })
}

fn entity_json(name: &str, table: &str, belongs_to: &[&str], has_many: &[&str]) -> Value {
    json!({
        "name": name,
        "table": table,
        "synonyms": [table],
        "dimensions": [],
        "measures": [{"name": format!("{table}_count"), "agg": "count", "grain": table}],
        "belongsTo": belongs_to,
        "hasMany": has_many,
        "hasOne": [],
    })
}

fn model_json() -> Value {
    let mut inv = entity_json("Inv", "inv", &["Acct"], &[]);
    inv["dimensions"] = json!([
        {"name": "status", "column": "status", "kind": "categorical", "values": ["paid"]}
    ]);
    inv["measures"].as_array_mut().unwrap().push(
        json!({"name": "inv_sum_net_amt", "agg": "sum", "column": "net_amt", "grain": "inv"}),
    );
    json!({
        "generatedAt": MODEL_AT,
        "entities": [
            entity_json("Acct", "acct", &["CustMaster"], &["Inv"]),
            entity_json("CustMaster", "cust_master", &[], &["Acct"]),
            inv,
            entity_json("InvStaging", "inv_staging", &[], &[]),
        ]
    })
}

fn verdicts_json() -> Value {
    json!({"verdicts": {ACCEPTED: "accepted", REJECTED: "rejected"}})
}

/// The committed `evals/glossary-hard.json`, read as it is.
fn glossary_hard() -> String {
    fs::read_to_string(Path::new(ROOT).join("evals/glossary-hard.json")).unwrap()
}

/// The files of a valid folder by name: schema.json, relationships.json,
/// semantic-model.json, verdicts.json and the hard glossary as glossary.json.
fn valid_files() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("schema.json".to_owned(), schema_json().to_string()),
        (
            "relationships.json".to_owned(),
            relationships_json().to_string(),
        ),
        ("semantic-model.json".to_owned(), model_json().to_string()),
        ("verdicts.json".to_owned(), verdicts_json().to_string()),
        ("glossary.json".to_owned(), glossary_hard()),
    ])
}

/// Writes `files` into the folder `folder`, creating it and any
/// subdirectory a file name holds.
fn write_folder(folder: &Path, files: &BTreeMap<String, String>) {
    for (name, content) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

/// Writes `files` as the `.datactx` folder of a data folder named
/// [`DATASET`] under `parent`, with a data file beside the folder, and
/// returns the `.datactx` folder.
fn dataset_folder(parent: &Path, files: &BTreeMap<String, String>) -> PathBuf {
    let data = parent.join(DATASET);
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("inv_staging.csv"), "id,acct_id\n1,1\n2,2\n").unwrap();
    let folder = data.join(".datactx");
    write_folder(&folder, files);
    folder
}

/// The stdout of `graph show` on `graph`, which must succeed.
fn show(graph: &Path) -> String {
    let output = success(&["graph", "show", "--graph", path_arg(graph)]);
    assert_eq!(output.lines().count(), 1, "{output}");
    output
}

/// The stdout of `graph export` on `graph`, which must succeed.
fn export(graph: &Path) -> String {
    let output = success(&["graph", "export", "--graph", path_arg(graph)]);
    assert!(output.ends_with("}\n"), "{output}");
    assert!(!output.ends_with("\n\n"), "{output}");
    output
}

/// The line of a successful `graph import-datactx` of `folder` into `graph`,
/// with `--source` when `source` is given.
fn import_datactx(folder: &Path, graph: &Path, source: Option<&str>) -> String {
    let mut args = vec![
        "graph",
        "import-datactx",
        path_arg(folder),
        "--graph",
        path_arg(graph),
    ];
    if let Some(source) = source {
        args.extend(["--source", source]);
    }
    let output = success(&args);
    assert_eq!(output.lines().count(), 1, "{output}");
    output
}

/// The `error:` line of a refused `graph import-datactx` of `folder` into
/// `graph`, bound to [`DATASET`].
fn refused_import(folder: &Path, graph: &Path) -> String {
    failure(&[
        "graph",
        "import-datactx",
        path_arg(folder),
        "--source",
        DATASET,
        "--graph",
        path_arg(graph),
    ])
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

/// The nodes of revision `index` of the export `document` of kind `kind`.
fn nodes<'a>(document: &'a Value, index: usize, kind: &str) -> Vec<&'a Value> {
    document["revisions"][index]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == kind)
        .collect()
}

/// Every directory and file under `root`, by path relative to it, with the
/// bytes of each file.
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                entries.insert(relative, None);
                pending.push(path);
            } else {
                entries.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    entries
}

/// A graph file `graph.db` in `dir` holding one imported revision and the two
/// decisions of verdicts.json, with the glossary terms.
fn decided_graph(dir: &Path) -> PathBuf {
    let folder = dataset_folder(&dir.join("first"), &valid_files());
    let graph = dir.join("graph.db");
    import_datactx(&folder, &graph, None);
    let document: Value = serde_json::from_str(&show(&graph)).unwrap();
    assert_eq!(document["revision"], 1);
    assert_eq!(relationship(&document, ACCEPTED)["decision"], "accepted");
    graph
}

/// Asserts that importing `files` into the decided graph `graph` is refused
/// with one error line that starts with `<folder>/<file>: <reason>`, and
/// that `graph show` and `graph export` print the same bytes before and
/// after.
fn assert_refused_unchanged(
    graph: &Path,
    parent: &Path,
    files: &BTreeMap<String, String>,
    file: &str,
    reason: &str,
) {
    let folder = dataset_folder(parent, files);
    let shown = show(graph);
    let exported = export(graph);
    let error = refused_import(&folder, graph);
    let expected = format!("error: {}: {reason}", folder.join(file).display());
    assert!(
        error.starts_with(&expected),
        "{error} does not start with {expected}"
    );
    assert_eq!(show(graph), shown, "{file}: {reason}");
    assert_eq!(export(graph), exported, "{file}: {reason}");
}

#[test]
fn an_import_gives_each_kind_its_status_and_records_the_verdicts_with_provenance() {
    let dir = scratch("statuses");
    let folder = dataset_folder(&dir.join("data"), &valid_files());
    let graph = dir.join("graph.db");

    let line = import_datactx(&folder, &graph, None);
    assert_eq!(
        line,
        "{\"source\":\"dataset-hard\",\"revision\":1,\"relationships\":2,\"entities\":4,\
         \"decisions\":2,\"glossaryTerms\":12}\n"
    );

    let document: Value = serde_json::from_str(&show(&graph)).unwrap();
    assert_eq!(document["schemaVersion"], GRAPH_SCHEMA_VERSION);
    assert_eq!(document["source"], DATASET);
    assert_eq!(document["revision"], 1);
    assert_eq!(document["observedAt"], SCHEMA_AT);
    let accepted = relationship(&document, ACCEPTED);
    assert_eq!(accepted["status"], "approved", "{accepted}");
    assert_eq!(accepted["decision"], "accepted", "{accepted}");
    assert_eq!(accepted["decidedBy"], "import:verdicts.json", "{accepted}");
    assert_eq!(accepted["decidedAt"], SCHEMA_AT, "{accepted}");
    assert_eq!(accepted["confidence"], 92, "{accepted}");
    // The rejected relationship is approved and rejected though
    // relationships.json no longer lists it.
    let rejected = relationship(&document, REJECTED);
    assert_eq!(rejected["status"], "approved", "{rejected}");
    assert_eq!(rejected["decision"], "rejected", "{rejected}");
    assert_eq!(rejected["decidedBy"], "import:verdicts.json", "{rejected}");
    assert_eq!(rejected["confidence"], Value::Null, "{rejected}");
    assert_eq!(rejected["cardinality"], Value::Null, "{rejected}");
    let undecided = relationship(&document, UNDECIDED);
    assert_eq!(undecided["status"], "inferred", "{undecided}");
    assert_eq!(undecided["decision"], Value::Null, "{undecided}");
    assert_eq!(undecided["decidedBy"], Value::Null, "{undecided}");
    assert_eq!(undecided["confidence"], 88, "{undecided}");
    assert_eq!(document["relationships"].as_array().unwrap().len(), 3);
    let entities = document["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 4, "{document}");
    for entity in entities {
        assert_eq!(entity["status"], "inferred", "{entity}");
    }

    let exported: Value = serde_json::from_str(&export(&graph)).unwrap();
    let from = |file: &str, generated_at: Value| json!({"file": file, "generatedAt": generated_at});
    for node in nodes(&exported, 0, "table")
        .into_iter()
        .chain(nodes(&exported, 0, "column"))
    {
        assert_eq!(node["status"], "observed", "{node}");
        assert_eq!(
            node["properties"]["importedFrom"],
            from("schema.json", json!(SCHEMA_AT)),
            "{node}"
        );
    }
    let relationships = nodes(&exported, 0, "relationship");
    assert_eq!(relationships.len(), 2);
    for node in relationships {
        assert_eq!(node["status"], "inferred", "{node}");
        assert_eq!(
            node["properties"]["importedFrom"],
            from("relationships.json", json!(RELATIONSHIPS_AT)),
            "{node}"
        );
    }
    for kind in ["entity", "dimension", "measure"] {
        let found = nodes(&exported, 0, kind);
        assert!(!found.is_empty(), "no {kind} in {exported}");
        for node in found {
            assert_eq!(node["status"], "inferred", "{node}");
            assert_eq!(
                node["properties"]["importedFrom"],
                from("semantic-model.json", json!(MODEL_AT)),
                "{node}"
            );
        }
    }
    for edge in exported["revisions"][0]["edges"].as_array().unwrap() {
        assert_ne!(edge["status"], "approved", "{edge}");
        assert!(edge["properties"]["importedFrom"].is_object(), "{edge}");
    }
    let decisions = exported["decisions"].as_array().unwrap();
    let decided: Vec<(&Value, &Value, &Value)> = decisions
        .iter()
        .map(|decision| {
            (
                &decision["key"],
                &decision["verdict"],
                &decision["recordedBy"],
            )
        })
        .collect();
    assert_eq!(
        decided,
        [
            (
                &json!(ACCEPTED),
                &json!("accepted"),
                &json!("import:verdicts.json")
            ),
            (
                &json!(REJECTED),
                &json!("rejected"),
                &json!("import:verdicts.json")
            ),
        ]
    );
    assert_eq!(decisions[0]["facts"]["confidence"], 92);
    assert_eq!(
        decisions[0]["node"]["properties"]["importedFrom"],
        from("relationships.json", json!(RELATIONSHIPS_AT))
    );
    assert_eq!(decisions[1]["facts"], Value::Null);
    assert_eq!(
        decisions[1]["node"]["properties"]["importedFrom"],
        from("verdicts.json", Value::Null)
    );
}

#[test]
fn the_committed_hard_glossary_becomes_twelve_generated_terms() {
    let dir = scratch("glossary-hard");
    let mut files = valid_files();
    files.remove("verdicts.json");
    let data = dir.join("data").join(DATASET);
    let folder = data.join(".datactx");
    write_folder(&folder, &files);
    // The glossary is the committed file, copied unchanged.
    fs::copy(
        Path::new(ROOT).join("evals/glossary-hard.json"),
        folder.join("glossary.json"),
    )
    .unwrap();
    let graph = dir.join("graph.db");

    let line: Value = serde_json::from_str(&import_datactx(&folder, &graph, None)).unwrap();
    assert_eq!(line["glossaryTerms"], 12, "{line}");
    assert_eq!(line["decisions"], 0, "{line}");

    let exported: Value = serde_json::from_str(&export(&graph)).unwrap();
    let terms: Vec<&Value> = exported["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "glossary-term")
        .collect();
    assert_eq!(terms.len(), 12, "{exported}");
    for term in terms {
        assert_eq!(term["element"], "node", "{term}");
        assert_eq!(term["status"], "generated", "{term}");
        assert_eq!(
            term["properties"]["provenance"]["source"], "finance-glossary.md",
            "{term}"
        );
        assert_eq!(
            term["properties"]["importedFrom"],
            json!({"file": "glossary.json", "generatedAt": 0}),
            "{term}"
        );
    }
    // Nothing of the glossary is approved, and no decision exists.
    assert_eq!(exported["decisions"], json!([]));
    assert!(!export(&graph).contains("\"approved\""));
}

#[test]
fn a_truncated_glossary_after_valid_files_leaves_the_graph_unchanged() {
    let dir = scratch("truncated-glossary");
    let graph = decided_graph(&dir);
    let mut files = valid_files();
    let glossary = files["glossary.json"].clone();
    files.insert(
        "glossary.json".to_owned(),
        glossary[..glossary.len() / 2].to_owned(),
    );
    assert_refused_unchanged(
        &graph,
        &dir.join("second"),
        &files,
        "glossary.json",
        "$: invalid JSON",
    );
}

#[test]
fn a_truncated_verdicts_file_after_valid_files_leaves_the_graph_unchanged() {
    let dir = scratch("truncated-verdicts");
    let graph = decided_graph(&dir);
    let mut files = valid_files();
    let verdicts = files["verdicts.json"].clone();
    files.insert(
        "verdicts.json".to_owned(),
        verdicts[..verdicts.len() - 3].to_owned(),
    );
    assert_refused_unchanged(
        &graph,
        &dir.join("second"),
        &files,
        "verdicts.json",
        "$: invalid JSON",
    );
}

#[test]
fn a_file_declaring_a_version_leaves_the_graph_unchanged() {
    let dir = scratch("version");
    let graph = decided_graph(&dir);
    for (file, key) in [
        ("schema.json", "formatVersion"),
        ("relationships.json", "version"),
        ("semantic-model.json", "schemaVersion"),
        ("verdicts.json", "version"),
        ("glossary.json", "version"),
    ] {
        let mut files = valid_files();
        let mut value: Value = serde_json::from_str(&files[file]).unwrap();
        value[key] = json!(2);
        files.insert(file.to_owned(), value.to_string());
        assert_refused_unchanged(
            &graph,
            &dir.join(format!("second-{file}")),
            &files,
            file,
            &format!("$.{key}: unsupported version 2"),
        );
    }
}

#[test]
fn a_folder_missing_a_required_file_leaves_the_graph_unchanged() {
    let dir = scratch("missing");
    let graph = decided_graph(&dir);
    for file in ["schema.json", "relationships.json", "semantic-model.json"] {
        let mut files = valid_files();
        files.remove(file);
        assert_refused_unchanged(
            &graph,
            &dir.join(format!("second-{file}")),
            &files,
            file,
            "no such file",
        );
    }
}

#[test]
fn a_graph_bound_to_another_source_is_refused_unchanged() {
    let dir = scratch("other-source");
    let graph = decided_graph(&dir);
    let folder = dataset_folder(&dir.join("second"), &valid_files());
    let shown = show(&graph);
    let exported = export(&graph);
    let error = failure(&[
        "graph",
        "import-datactx",
        path_arg(&folder),
        "--source",
        "elsewhere",
        "--graph",
        path_arg(&graph),
    ]);
    assert!(error.contains("elsewhere"), "{error}");
    assert_eq!(show(&graph), shown);
    assert_eq!(export(&graph), exported);
}

#[test]
fn approval_claims_outside_verdicts_json_are_refused_and_create_no_graph() {
    let dir = scratch("claims");
    for (file, pointer, key, path) in [
        (
            "relationships.json",
            "/relationships/0",
            "status",
            "$.relationships[0].status",
        ),
        (
            "semantic-model.json",
            "/entities/0",
            "decision",
            "$.entities[0].decision",
        ),
        (
            "semantic-model.json",
            "/entities/2/measures/1",
            "status",
            "$.entities[2].measures[1].status",
        ),
        (
            "glossary.json",
            "/entries/0",
            "status",
            "$.entries[0].status",
        ),
        (
            "schema.json",
            "/tables/0/columns/0",
            "verdict",
            "$.tables[0].columns[0].verdict",
        ),
    ] {
        let mut files = valid_files();
        let mut value: Value = serde_json::from_str(&files[file]).unwrap();
        let claim = if key == "status" {
            json!("approved")
        } else {
            json!("accepted")
        };
        value.pointer_mut(pointer).unwrap()[key] = claim;
        files.insert(file.to_owned(), value.to_string());
        let folder = dataset_folder(&dir.join(format!("{file}-{key}")), &files);
        let graph = dir.join("graph.db");
        let error = failure(&[
            "graph",
            "import-datactx",
            path_arg(&folder),
            "--graph",
            path_arg(&graph),
        ]);
        let expected = format!(
            "error: {}: {path}: an approval claim",
            folder.join(file).display()
        );
        assert!(error.starts_with(&expected), "{error}");
        assert!(!graph.exists(), "{file} {key}");
    }
}

#[test]
fn derived_files_beside_the_five_change_nothing() {
    let dir = scratch("derived");
    let plain = dataset_folder(&dir.join("plain"), &valid_files());
    let mut files = valid_files();
    for (name, content) in [
        ("term-embeddings.json", "{\"terms\": [0.1, "),
        ("semantic-model.yaml", "entities: [unclosed\n  - :"),
        ("inspect-summary.md", "# Inspect summary\n"),
        ("okf/index.json", "not json"),
        ("evals/cases.json", "{"),
    ] {
        files.insert(name.to_owned(), content.to_owned());
    }
    let extra = dataset_folder(&dir.join("extra"), &files);

    let plain_graph = dir.join("plain.db");
    let extra_graph = dir.join("extra.db");
    assert_eq!(
        import_datactx(&plain, &plain_graph, None),
        import_datactx(&extra, &extra_graph, None)
    );
    assert_eq!(show(&plain_graph), show(&extra_graph));
    assert_eq!(export(&plain_graph), export(&extra_graph));
}

#[test]
fn an_import_writes_nothing_into_the_folder_or_its_parent() {
    let dir = scratch("read-only");
    let mut files = valid_files();
    files.insert(
        "semantic-model.yaml".to_owned(),
        "entities: []\n".to_owned(),
    );
    files.insert(
        "inspect-summary.md".to_owned(),
        "# Inspect summary\n".to_owned(),
    );
    let folder = dataset_folder(&dir.join("data"), &files);
    let parent = folder.parent().unwrap().to_path_buf();
    fs::create_dir(dir.join("graphs")).unwrap();
    let graph = dir.join("graphs/graph.db");
    let before = tree(&parent);
    assert!(before.contains_key(Path::new(".datactx/schema.json")));
    assert!(before.contains_key(Path::new("inv_staging.csv")));

    // A successful import.
    import_datactx(&folder, &graph, None);
    assert_eq!(tree(&parent), before);

    // A graph path inside the folder is refused, and nothing is created.
    let inside = folder.join("graph.db");
    let error = failure(&[
        "graph",
        "import-datactx",
        path_arg(&folder),
        "--graph",
        path_arg(&inside),
    ]);
    assert!(error.contains(".datactx"), "{error}");
    assert_eq!(tree(&parent), before);

    // A graph bound to another source is refused after the files are read.
    failure(&[
        "graph",
        "import-datactx",
        path_arg(&folder),
        "--source",
        "elsewhere",
        "--graph",
        path_arg(&graph),
    ]);
    assert_eq!(tree(&parent), before);

    // A folder with a file that is refused is not written to either.
    let mut broken = files.clone();
    broken.insert("glossary.json".to_owned(), "{\"entries\": [".to_owned());
    let broken = dataset_folder(&dir.join("broken"), &broken);
    let broken_parent = broken.parent().unwrap().to_path_buf();
    let broken_before = tree(&broken_parent);
    failure(&[
        "graph",
        "import-datactx",
        path_arg(&broken),
        "--graph",
        path_arg(&dir.join("graphs/other.db")),
    ]);
    assert_eq!(tree(&broken_parent), broken_before);
    assert!(!dir.join("graphs/other.db").exists());
    assert_eq!(tree(&parent), before);
}

#[test]
fn two_imports_of_one_folder_into_new_graphs_print_the_same_bytes() {
    let dir = scratch("deterministic");
    let folder = dataset_folder(&dir.join("data"), &valid_files());
    let first = dir.join("first.db");
    let second = dir.join("second.db");
    assert_eq!(
        import_datactx(&folder, &first, None),
        import_datactx(&folder, &second, None)
    );
    assert_eq!(show(&first), show(&second));
    assert_eq!(export(&first), export(&second));
}

/// Exports `graph`, imports the export into a new graph file and asserts the
/// second export is byte-equal and `graph show` prints the same bytes.
fn assert_round_trip(dir: &Path, graph: &Path) -> Value {
    let exported = export(graph);
    let document = dir.join("export.json");
    fs::write(&document, &exported).unwrap();
    let copy = dir.join("copy.db");
    let parsed: Value = serde_json::from_str(&exported).unwrap();

    let line = success(&[
        "graph",
        "import",
        path_arg(&document),
        "--graph",
        path_arg(&copy),
    ]);
    assert_eq!(
        line,
        format!(
            "{{\"source\":{},\"revisions\":{},\"decisions\":{},\"items\":{}}}\n",
            parsed["source"],
            parsed["revisions"].as_array().unwrap().len(),
            parsed["decisions"].as_array().unwrap().len(),
            parsed["items"].as_array().unwrap().len(),
        )
    );
    assert_eq!(export(&copy), exported);
    assert_eq!(show(&copy), show(graph));
    parsed
}

#[test]
fn an_imported_graph_with_two_revisions_and_its_decision_history_round_trips() {
    let dir = scratch("round-trip");
    let graph = decided_graph(&dir);
    success(&["graph", "accept", UNDECIDED, "--graph", path_arg(&graph)]);
    // A second import of the same source appends a revision and reverses
    // the accepted verdict, which stays in the history.
    let mut files = valid_files();
    files.insert(
        "verdicts.json".to_owned(),
        json!({"verdicts": {ACCEPTED: "rejected"}}).to_string(),
    );
    let second = dataset_folder(&dir.join("second"), &files);
    import_datactx(&second, &graph, Some(DATASET));

    let document = assert_round_trip(&dir, &graph);
    assert_eq!(document["revisions"].as_array().unwrap().len(), 2);
    let history: Vec<(&Value, &Value, &Value)> = document["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|decision| {
            (
                &decision["key"],
                &decision["verdict"],
                &decision["recordedBy"],
            )
        })
        .collect();
    assert_eq!(
        history,
        [
            (
                &json!(ACCEPTED),
                &json!("accepted"),
                &json!("import:verdicts.json")
            ),
            (
                &json!(REJECTED),
                &json!("rejected"),
                &json!("import:verdicts.json")
            ),
            (&json!(UNDECIDED), &json!("accepted"), &json!("cli")),
            (
                &json!(ACCEPTED),
                &json!("rejected"),
                &json!("import:verdicts.json")
            ),
        ]
    );
    assert_eq!(document["items"].as_array().unwrap().len(), 12);
    let shown: Value = serde_json::from_str(&show(&dir.join("copy.db"))).unwrap();
    let accepted = relationship(&shown, ACCEPTED);
    assert_eq!(accepted["decision"], "rejected", "{accepted}");
    assert_eq!(relationship(&shown, UNDECIDED)["decidedBy"], "cli");
}

#[test]
fn a_discovered_graph_with_a_conflict_round_trips() {
    let dir = scratch("round-trip-conflict");
    let users = dir.join("users.csv");
    let payments = dir.join("payments.csv");
    fs::copy(Path::new(ROOT).join("fixtures/data/users.csv"), &users).unwrap();
    fs::copy(
        Path::new(ROOT).join("fixtures/data/payments.csv"),
        &payments,
    )
    .unwrap();
    let graph = dir.join("graph.db");
    let record = [
        "discover",
        path_arg(&users),
        path_arg(&payments),
        "--graph",
        path_arg(&graph),
    ];
    let key = "payments.user_id->users.id";
    success(&record);
    success(&["graph", "accept", key, "--graph", path_arg(&graph)]);
    // payments loses its user_id column, which the second run records as a
    // conflict of the accepted relationship.
    let changed: String = fs::read_to_string(&payments)
        .unwrap()
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(',').collect();
            format!("{},{}\n", fields[0], fields[2])
        })
        .collect();
    fs::write(&payments, changed).unwrap();
    let output = noetaxis(&record);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));

    let document = assert_round_trip(&dir, &graph);
    assert_eq!(document["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(
        document["revisions"][1]["conflicts"][0]["reason"],
        "endpoint-missing"
    );
    assert_eq!(document["decisions"][0]["recordedBy"], "cli");
}

#[test]
fn the_export_carries_the_format_and_graph_schema_versions_of_the_build() {
    let dir = scratch("versions");
    let folder = dataset_folder(&dir.join("data"), &valid_files());
    let graph = dir.join("graph.db");
    import_datactx(&folder, &graph, None);
    let output = export(&graph);
    assert!(
        output.starts_with(&format!(
            "{{\n  \"format\": \"{PORTABLE_FORMAT}\",\n  \"formatVersion\": \
             {PORTABLE_FORMAT_VERSION},\n  \"graphSchemaVersion\": {GRAPH_SCHEMA_VERSION},\n"
        )),
        "{}",
        &output[..200]
    );
    let document: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(document["format"], "noetaxis-graph");
    assert_eq!(document["formatVersion"], PORTABLE_FORMAT_VERSION);
    assert_eq!(document["graphSchemaVersion"], GRAPH_SCHEMA_VERSION);
    assert_eq!(document["source"], DATASET);
}

#[test]
fn a_document_that_is_refused_leaves_the_target_unchanged_or_uncreated() {
    let dir = scratch("refused-document");
    let folder = dataset_folder(&dir.join("data"), &valid_files());
    let graph = dir.join("graph.db");
    import_datactx(&folder, &graph, None);
    let exported = export(&graph);
    let valid: Value = serde_json::from_str(&exported).unwrap();
    let empty = dir.join("empty.db");
    // An empty graph file: one export of a missing file is refused, and
    // an import of a document without revisions binds nothing.
    let nothing = dir.join("nothing.json");
    fs::write(
        &nothing,
        json!({
            "format": "noetaxis-graph",
            "formatVersion": PORTABLE_FORMAT_VERSION,
            "graphSchemaVersion": GRAPH_SCHEMA_VERSION,
            "source": null,
            "revisions": [],
            "decisions": [],
            "items": [],
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        success(&[
            "graph",
            "import",
            path_arg(&nothing),
            "--graph",
            path_arg(&empty)
        ]),
        "{\"source\":null,\"revisions\":0,\"decisions\":0,\"items\":0}\n"
    );
    let empty_export = export(&empty);

    let edit = |change: &dyn Fn(&mut Value)| {
        let mut document = valid.clone();
        change(&mut document);
        document.to_string()
    };
    let cases: [(&str, String, &[&str]); 7] = [
        (
            "format-version",
            edit(&|document| document["formatVersion"] = json!(2)),
            &[
                "$.formatVersion: unsupported format version 2",
                "format version 1 only",
            ],
        ),
        (
            "graph-schema-version",
            edit(&|document| document["graphSchemaVersion"] = json!(GRAPH_SCHEMA_VERSION + 1)),
            &[
                "$.graphSchemaVersion: unsupported graph schema version",
                "only",
            ],
        ),
        (
            "invalid-json",
            exported[..exported.len() / 2].to_owned(),
            &["$: invalid JSON"],
        ),
        (
            "wrong-shape",
            edit(&|document| document["revisions"] = json!("none")),
            &["$.revisions: "],
        ),
        (
            "missing-section",
            edit(&|document| {
                document.as_object_mut().unwrap().remove("decisions");
            }),
            &["$: ", "decisions"],
        ),
        (
            "approved-node",
            edit(&|document| document["revisions"][0]["nodes"][1]["status"] = json!("approved")),
            &[
                "$.revisions[0].nodes[1].status",
                "only the decision history",
            ],
        ),
        (
            "approved-item",
            edit(&|document| document["items"][0]["status"] = json!("approved")),
            &["$.items[0].status", "only the decision history"],
        ),
    ];
    for (name, content, reasons) in cases {
        let file = dir.join(format!("{name}.json"));
        fs::write(&file, content).unwrap();
        let prefix = format!("error: {}: ", file.display());
        for (target, existed) in [
            (dir.join(format!("{name}.db")), false),
            (empty.clone(), true),
            (graph.clone(), true),
        ] {
            let before = existed.then(|| export(&target));
            let error = failure(&[
                "graph",
                "import",
                path_arg(&file),
                "--graph",
                path_arg(&target),
            ]);
            assert!(error.starts_with(&prefix), "{name}: {error}");
            for reason in reasons {
                assert!(error.contains(reason), "{name}: {error} lacks {reason}");
            }
            match before {
                Some(before) => assert_eq!(export(&target), before, "{name}"),
                None => assert!(!target.exists(), "{name}"),
            }
        }
    }
    assert_eq!(export(&empty), empty_export);
}

#[test]
fn a_document_is_never_merged_into_a_graph_that_holds_anything() {
    let dir = scratch("non-empty");
    let graph = decided_graph(&dir);
    let other = dir.join("other.db");
    import_datactx(
        &dataset_folder(&dir.join("other"), &valid_files()),
        &other,
        None,
    );
    let document = dir.join("export.json");
    fs::write(&document, export(&other)).unwrap();

    let shown = show(&graph);
    let exported = export(&graph);
    let error = failure(&[
        "graph",
        "import",
        path_arg(&document),
        "--graph",
        path_arg(&graph),
    ]);
    assert!(error.contains("the graph is not empty"), "{error}");
    assert!(error.contains(path_arg(&graph)), "{error}");
    assert_eq!(show(&graph), shown);
    assert_eq!(export(&graph), exported);
}

#[test]
fn export_of_a_missing_graph_or_a_path_inside_a_datactx_folder_creates_nothing() {
    let dir = scratch("export-missing");
    let missing = dir.join("missing.db");
    failure(&["graph", "export", "--graph", path_arg(&missing)]);
    assert!(!missing.exists());

    let datactx = dir.join(".datactx");
    fs::create_dir(&datactx).unwrap();
    let inside = datactx.join("graph.db");
    let error = failure(&["graph", "export", "--graph", path_arg(&inside)]);
    assert!(error.contains(".datactx"), "{error}");
    let document = dir.join("nothing.json");
    fs::write(&document, "{}").unwrap();
    failure(&[
        "graph",
        "import",
        path_arg(&document),
        "--graph",
        path_arg(&inside),
    ]);
    assert_eq!(fs::read_dir(&datactx).unwrap().count(), 0);
}

#[test]
fn a_folder_that_does_not_exist_is_an_error_naming_it() {
    let dir = scratch("no-folder");
    let folder = dir.join("absent/.datactx");
    let graph = dir.join("graph.db");
    let error = failure(&[
        "graph",
        "import-datactx",
        path_arg(&folder),
        "--graph",
        path_arg(&graph),
    ]);
    assert!(
        error.starts_with(&format!("error: {}: ", folder.display())),
        "{error}"
    );
    assert!(!graph.exists());
}

#[test]
fn commands_without_their_arguments_are_usage_errors_that_create_nothing() {
    let dir = scratch("usage");
    let folder = dataset_folder(&dir.join("data"), &valid_files());
    let graph = dir.join("graph.db");
    let document = dir.join("export.json");
    fs::write(&document, "{}").unwrap();
    for args in [
        &["graph", "import-datactx", path_arg(&folder)][..],
        &["graph", "import-datactx", "--graph", path_arg(&graph)],
        &[
            "graph",
            "import-datactx",
            path_arg(&folder),
            "--graph",
            path_arg(&graph),
            "--source",
        ],
        &["graph", "export"],
        &["graph", "export", path_arg(&graph)],
        &["graph", "import", path_arg(&document)],
        &["graph", "import", "--graph", path_arg(&graph)],
    ] {
        let output = noetaxis(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!text(&output.stderr).is_empty(), "{args:?}");
        assert!(!graph.exists(), "{args:?}");
    }
}

#[test]
fn help_of_the_three_commands_lists_the_output_form_and_exit_statuses() {
    let graph_help = success(&["graph", "--help"]);
    for name in ["import-datactx", "export", "import"] {
        assert!(graph_help.contains(name), "{graph_help}");
    }
    for (name, output) in [
        (
            "import-datactx",
            "{\"source\",\"revision\",\"relationships\",\"entities\",\"decisions\",\"glossaryTerms\"}",
        ),
        (
            "export",
            "{\"format\",\"formatVersion\",\"graphSchemaVersion\",\"source\",",
        ),
        (
            "import",
            "{\"source\",\"revisions\",\"decisions\",\"items\"}",
        ),
    ] {
        let help = success(&["graph", name, "--help"]);
        for text in [
            "--graph <FILE>",
            output,
            "Exit status:",
            "0  The",
            "1  An error",
            "2  A usage error",
        ] {
            assert!(
                help.contains(text),
                "graph {name} help lacks {text:?}:\n{help}"
            );
        }
    }
}
