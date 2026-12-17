//! Import check: the `.datactx` folders the TypeScript oracle (QueryPad)
//! wrote, imported by the `noetaxis` binary into graph files.
//!
//! This is the port of `test/parity/datactx-import.test.ts`, which ran the
//! oracle's `inspect` live.
//! The folders are the committed `tests/fixtures/querypad-final/`, captured
//! from the oracle's own code at commit
//! 01473a87b16403848faa530d65523ca6307c5927 (tag `querypad-final`) and never
//! regenerated; its README says exactly how each was produced.
//!
//! Each test copies a captured folder as `<tmp>/<dataset>/.datactx/`, with the
//! dataset's top-level data files beside it, as `inspect` left them, under
//! `CARGO_TARGET_TMPDIR`, and runs the built binary from the repository root:
//! `graph import-datactx <tmp>/<dataset>/.datactx --graph <tmp>/g.db`, which
//! binds the graph to the source `<dataset>`, then `graph show` and
//! `graph export`.
//! Every expectation is read from the captured JSON files, never from values
//! written here:
//!
//! - for `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, `graph
//!   show` lists exactly the relationships of relationships.json, with the
//!   same from and to table and column, confidence and cardinality, each
//!   inferred with no decision, and the entities of semantic-model.json with
//!   the same name, table, belongsTo, hasMany and hasOne, in order;
//! - in the `graph export` document, every table, column, relationship,
//!   entity, dimension and measure node of the revision carries
//!   `importedFrom`, the name of the file it came from and that file's
//!   `generatedAt`, and the revision holds one node of each kind per item of
//!   those files.
//!
//! The curated folder of `evals/dataset-hard` holds the verdicts.json written
//! before `inspect`, which accepts the first and rejects the last of the keys
//! the oracle inferred, in sorted order, and the committed
//! `evals/glossary-hard.json` copied unchanged as glossary.json after it.
//! Both keys are approved with the matching decision recorded by
//! `import:verdicts.json`, the rejected one although relationships.json no
//! longer lists it, every other relationship stays inferred, and the 12
//! glossary entries are generated glossary terms naming their source and
//! glossary.json.
//! Beyond the TypeScript check, which produced both folders live in one run,
//! the curated folder's table profiles and relationships are checked to be
//! those of the uncurated `dataset-hard/` capture without the rejected
//! relationship, so the two captures cannot drift apart.
//! A term-embeddings.json of arbitrary content, a file the import never reads,
//! changes neither the export nor the show output.
//! The listing and the bytes of every copy, data files and `.datactx` alike,
//! are the same before and after each import, and committed files are only
//! ever read.
//!
//! How to read a failure: each assertion names what it compares, the captured
//! file it reads and the key or node at fault.
//! A difference is a regression in the import, or a deliberate change to fix
//! here with its reason, never by editing the captured folders.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Number, Value, json};

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The captured oracle output.
const CAPTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/querypad-final");

/// Who the decisions of an imported verdicts.json are recorded by.
const VERDICTS_RECORDER: &str = "import:verdicts.json";

/// The committed glossary the curated folder holds as glossary.json.
const HARD_GLOSSARY: &str = "evals/glossary-hard.json";

/// A dataset: its folder under the root and its captured folder.
#[derive(Clone, Copy)]
struct Dataset {
    folder: &'static str,
    captured: &'static str,
}

const DATA: Dataset = Dataset {
    folder: "fixtures/data",
    captured: "data",
};
const EVAL: Dataset = Dataset {
    folder: "evals/dataset",
    captured: "dataset",
};
const EVAL_HARD: Dataset = Dataset {
    folder: "evals/dataset-hard",
    captured: "dataset-hard",
};
const EVAL_HARD_CURATED: Dataset = Dataset {
    folder: "evals/dataset-hard",
    captured: "dataset-hard-curated",
};

// ---- Processes and files -------------------------------------------------------

/// The stdout of a `noetaxis` run from the root that must succeed without
/// writing to stderr.
fn noetaxis(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .current_dir(ROOT)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn path_arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A fresh, empty directory named `name` under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("querypad-import")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The names of the top-level non-hidden regular files of `folder`.
fn data_files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "{} has data files", folder.display());
    names
}

/// A copy of `dataset` as `inspect` left it, in `<work>/<dataset folder
/// name>/`: its top-level data files and the captured folder as `.datactx`.
/// Returns the copy.
fn copy_dataset(dataset: Dataset, work: &Path) -> PathBuf {
    let source = Path::new(ROOT).join(dataset.folder);
    let copy = work.join(source.file_name().unwrap());
    let datactx = copy.join(".datactx");
    fs::create_dir_all(&datactx).unwrap();
    for name in data_files(&source) {
        fs::copy(source.join(&name), copy.join(&name)).unwrap();
    }
    let captured = Path::new(CAPTURE).join(dataset.captured);
    for entry in fs::read_dir(&captured).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file(), "{:?}", entry.path());
        fs::copy(entry.path(), datactx.join(entry.file_name())).unwrap();
    }
    copy
}

/// Every directory and file under `root`, by path relative to it, with the
/// bytes of each file.
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                entries.insert(relative, None);
                pending.push(path);
            } else {
                assert!(file_type.is_file(), "{} is a regular file", path.display());
                entries.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    entries
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The JSON document the binary printed, which ends with one newline.
fn parse_document(output: &str, what: &str) -> Value {
    assert!(output.ends_with("}\n"), "{what}: {output}");
    assert!(!output.ends_with("\n\n"), "{what}: {output}");
    serde_json::from_str(output).unwrap()
}

fn list<'a>(value: &'a Value, what: &str) -> &'a Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what} is not a list: {value}"))
}

fn string<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is not a string: {value}"))
}

/// `value` with every number as a double, as the oracle check's `JSON.parse`
/// read it, so `1` and `1.0` are the same number.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Number(number) => Value::Number(Number::from_f64(number.as_f64().unwrap()).unwrap()),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

// ---- The captured files ----------------------------------------------------------

/// What the oracle's `inspect` wrote into a `.datactx` folder.
struct Generated {
    schema: Value,
    relationships: Value,
    semantic_model: Value,
}

fn read_generated(datactx: &Path) -> Generated {
    Generated {
        schema: read_json(&datactx.join("schema.json")),
        relationships: read_json(&datactx.join("relationships.json")),
        semantic_model: read_json(&datactx.join("semantic-model.json")),
    }
}

/// The oracle's `relationshipKey` of a relationship.
fn relationship_key(relationship: &Value) -> String {
    let part = |end: &str| {
        format!(
            "{}.{}",
            string(&relationship[end]["table"], "table"),
            string(&relationship[end]["column"], "column")
        )
    };
    format!("{}->{}", part("from"), part("to"))
}

/// The endpoints of a relationship, without any other key.
fn endpoint(value: &Value) -> Value {
    json!({"table": string(&value["table"], "table"), "column": string(&value["column"], "column")})
}

/// A relationship of `graph show` without a decision, as the import must
/// print a relationship of relationships.json without a verdict.
fn undecided(relationship: &Value) -> Value {
    canonical(&json!({
        "from": endpoint(&relationship["from"]),
        "to": endpoint(&relationship["to"]),
        "confidence": relationship["confidence"],
        "cardinality": relationship["cardinality"],
        "status": "inferred",
        "decision": null,
        "decidedBy": null,
        "decidedAt": null,
    }))
}

/// The relationships of relationships.json by key, each listed once.
fn oracle_relationships(generated: &Generated) -> BTreeMap<String, Value> {
    let mut relationships = BTreeMap::new();
    for relationship in list(
        &generated.relationships["relationships"],
        "relationships.json relationships",
    ) {
        let key = relationship_key(relationship);
        assert!(
            relationships
                .insert(key.clone(), relationship.clone())
                .is_none(),
            "relationships.json lists {key} more than once"
        );
    }
    relationships
}

/// An entity as compared: its name, table and associations.
fn compared_entity(entity: &Value) -> Value {
    json!({
        "name": string(&entity["name"], "name"),
        "table": string(&entity["table"], "table"),
        "belongsTo": entity["belongsTo"],
        "hasMany": entity["hasMany"],
        "hasOne": entity["hasOne"],
    })
}

fn oracle_entities(generated: &Generated) -> Vec<Value> {
    list(
        &generated.semantic_model["entities"],
        "semantic-model.json entities",
    )
    .iter()
    .map(compared_entity)
    .collect()
}

// ---- The binary's output -----------------------------------------------------------

/// The relationships of a `graph show` document by key, with the compared
/// fields, each listed once.
fn shown_relationships(show: &Value) -> BTreeMap<String, Value> {
    let mut relationships = BTreeMap::new();
    for relationship in list(&show["relationships"], "graph show relationships") {
        let key = string(&relationship["key"], "key").to_owned();
        let compared = canonical(&json!({
            "from": endpoint(&relationship["from"]),
            "to": endpoint(&relationship["to"]),
            "confidence": relationship["confidence"],
            "cardinality": relationship["cardinality"],
            "status": relationship["status"],
            "decision": relationship["decision"],
            "decidedBy": relationship["decidedBy"],
            "decidedAt": relationship["decidedAt"],
        }));
        assert!(
            relationships.insert(key.clone(), compared).is_none(),
            "graph show lists {key} more than once"
        );
    }
    relationships
}

fn shown_entities(show: &Value) -> Vec<Value> {
    list(&show["entities"], "graph show entities")
        .iter()
        .map(compared_entity)
        .collect()
}

/// The nodes of the only revision of an export document.
fn revision_nodes(exported: &Value) -> &Vec<Value> {
    let revisions = list(&exported["revisions"], "export revisions");
    assert_eq!(revisions.len(), 1, "the import recorded one revision");
    list(&revisions[0]["nodes"], "export revision nodes")
}

/// The output of an import and of `graph show` and `graph export` after it.
struct Imported {
    show_output: String,
    show: Value,
    export_output: String,
    exported: Value,
}

/// Imports `<copy>/.datactx` into the new graph file `graph`, after checking
/// that the copy, data files and `.datactx` alike, is unchanged by it, and
/// returns the `graph show` and `graph export` output.
fn import_datactx(copy: &Path, graph: &Path) -> Imported {
    assert!(!graph.exists(), "{} does not exist yet", graph.display());
    let before = tree(copy);
    assert!(
        before.contains_key(Path::new(".datactx")),
        "the copy holds the .datactx folder"
    );
    let line = noetaxis(&[
        "graph",
        "import-datactx",
        path_arg(&copy.join(".datactx")),
        "--graph",
        path_arg(graph),
    ]);
    assert_eq!(line.lines().count(), 1, "{line}");
    assert_eq!(tree(copy), before, "the import changed nothing in the copy");
    let show_output = noetaxis(&["graph", "show", "--graph", path_arg(graph)]);
    let export_output = noetaxis(&["graph", "export", "--graph", path_arg(graph)]);
    Imported {
        show: parse_document(&show_output, "graph show"),
        exported: parse_document(&export_output, "graph export"),
        show_output,
        export_output,
    }
}

/// The `importedFrom` of a node from `file`: its name and its `generatedAt`.
fn imported_from(file: &str, document: &Value) -> Value {
    assert!(
        document["generatedAt"].is_number(),
        "generatedAt of {file}: {}",
        document["generatedAt"]
    );
    json!({"file": file, "generatedAt": document["generatedAt"]})
}

/// Asserts that every table, column, relationship, entity, dimension and
/// measure node of the export's revision names the file it came from and
/// that file's `generatedAt`, and that the revision holds one node per item
/// of those files.
fn assert_node_provenance(
    exported: &Value,
    generated: &Generated,
    expected_keys: &BTreeSet<String>,
) {
    let origins: BTreeMap<&str, (&str, &Value)> = BTreeMap::from([
        ("table", ("schema.json", &generated.schema)),
        ("column", ("schema.json", &generated.schema)),
        (
            "relationship",
            ("relationships.json", &generated.relationships),
        ),
        ("entity", ("semantic-model.json", &generated.semantic_model)),
        (
            "dimension",
            ("semantic-model.json", &generated.semantic_model),
        ),
        (
            "measure",
            ("semantic-model.json", &generated.semantic_model),
        ),
    ]);
    let mut counts: BTreeMap<&str, usize> = origins.keys().map(|kind| (*kind, 0)).collect();
    let mut relationship_keys = BTreeSet::new();
    for node in revision_nodes(exported) {
        let id = &node["id"];
        let kind = string(&node["kind"], "kind");
        let Some((file, document)) = origins.get(kind) else {
            continue;
        };
        *counts.get_mut(kind).unwrap() += 1;
        assert_eq!(
            canonical(&node["properties"]["importedFrom"]),
            canonical(&imported_from(file, document)),
            "importedFrom of {id}"
        );
        if kind == "relationship" {
            relationship_keys.insert(string(&node["properties"]["key"], "key").to_owned());
        }
    }

    let tables = list(&generated.schema["tables"], "schema.json tables");
    let entities = list(
        &generated.semantic_model["entities"],
        "semantic-model.json entities",
    );
    let total = |items: &Vec<Value>, key: &str| -> usize {
        items.iter().map(|item| list(&item[key], key).len()).sum()
    };
    assert_eq!(
        counts,
        BTreeMap::from([
            ("table", tables.len()),
            ("column", total(tables, "columns")),
            ("relationship", expected_keys.len()),
            ("entity", entities.len()),
            ("dimension", total(entities, "dimensions")),
            ("measure", total(entities, "measures")),
        ]),
        "nodes of the revision per kind"
    );
    assert_eq!(
        &relationship_keys, expected_keys,
        "relationship nodes of the revision"
    );
}

// ---- Tests ---------------------------------------------------------------------------

/// Imports the captured folder of `dataset` and checks its relationships,
/// entities and provenance against the captured files.
fn assert_imports_as_captured(dataset: Dataset, name: &str) {
    let work = scratch(name);
    let copy = copy_dataset(dataset, &work);
    let generated = read_generated(&copy.join(".datactx"));
    let Imported { show, exported, .. } = import_datactx(&copy, &work.join("g.db"));

    let expected = oracle_relationships(&generated);
    assert!(
        !expected.is_empty(),
        "the oracle inferred relationships for {}",
        dataset.folder
    );
    assert_eq!(
        shown_relationships(&show),
        expected
            .iter()
            .map(|(key, relationship)| (key.clone(), undecided(relationship)))
            .collect::<BTreeMap<_, _>>(),
        "the relationships of graph show for {}",
        dataset.folder
    );
    assert_eq!(
        shown_entities(&show),
        oracle_entities(&generated),
        "the entities of graph show for {}",
        dataset.folder
    );
    assert_node_provenance(&exported, &generated, &expected.keys().cloned().collect());
}

#[test]
fn the_oracle_datactx_of_fixtures_data_imports_with_its_relationships_entities_and_provenance() {
    assert_imports_as_captured(DATA, "data");
}

#[test]
fn the_oracle_datactx_of_evals_dataset_imports_with_its_relationships_entities_and_provenance() {
    assert_imports_as_captured(EVAL, "dataset");
}

#[test]
fn the_oracle_datactx_of_evals_dataset_hard_imports_with_its_relationships_entities_and_provenance()
{
    assert_imports_as_captured(EVAL_HARD, "dataset-hard");
}

#[test]
fn verdicts_and_the_committed_glossary_on_evals_dataset_hard_become_decisions_and_generated_terms()
{
    // The accepted and the rejected key are the first and the last of the
    // keys the oracle inferred, in sorted order, as the TypeScript check
    // picked them; the captured verdicts.json must hold exactly those.
    let uncurated = read_generated(&Path::new(CAPTURE).join(EVAL_HARD.captured));
    let inferred_keys: Vec<String> = oracle_relationships(&uncurated).into_keys().collect();
    assert!(
        inferred_keys.len() >= 3,
        "the oracle inferred at least three relationships for evals/dataset-hard"
    );
    let accepted_key = inferred_keys[0].as_str();
    let rejected_key = inferred_keys[inferred_keys.len() - 1].as_str();
    assert_eq!(
        read_json(&Path::new(CAPTURE).join("dataset-hard-curated/verdicts.json")),
        json!({
            "verdicts": {accepted_key: "accepted", rejected_key: "rejected"},
            "overrides": [],
        }),
        "the captured verdicts.json accepts the first and rejects the last inferred key"
    );

    let work = scratch("dataset-hard-curated");
    let copy = copy_dataset(EVAL_HARD_CURATED, &work);
    let datactx = copy.join(".datactx");
    let generated = read_generated(&datactx);
    let curated = oracle_relationships(&generated);
    assert!(
        !curated.contains_key(rejected_key),
        "inspect removed the rejected {rejected_key} from relationships.json"
    );
    let accepted = curated
        .get(accepted_key)
        .unwrap_or_else(|| panic!("relationships.json still lists the accepted {accepted_key}"));

    // Not in the TypeScript check, which ran inspect live: the curated
    // capture is the uncurated one, which querypad_parity.rs compares with
    // the Rust output, with the rejected relationship removed and nothing
    // else changed, so an edit of either capture fails here.
    let without_generated_at = |tables: &Value| -> Value {
        let mut tables = tables.clone();
        for table in tables.as_array_mut().unwrap() {
            table.as_object_mut().unwrap().remove("generatedAt");
        }
        tables
    };
    assert_eq!(
        without_generated_at(&generated.schema["tables"]),
        without_generated_at(&uncurated.schema["tables"]),
        "the table profiles of the curated and the uncurated capture"
    );
    let uncurated_kept: Vec<&Value> = list(
        &uncurated.relationships["relationships"],
        "relationships.json relationships",
    )
    .iter()
    .filter(|relationship| relationship_key(relationship) != rejected_key)
    .collect();
    assert_eq!(
        list(
            &generated.relationships["relationships"],
            "relationships.json relationships"
        )
        .iter()
        .collect::<Vec<_>>(),
        uncurated_kept,
        "the curated relationships are the uncurated ones without {rejected_key}, in order"
    );

    // The committed glossary, unchanged.
    assert_eq!(
        fs::read(datactx.join("glossary.json")).unwrap(),
        fs::read(Path::new(ROOT).join(HARD_GLOSSARY)).unwrap(),
        "glossary.json is the committed {HARD_GLOSSARY}, byte for byte"
    );
    let glossary = read_json(&datactx.join("glossary.json"));
    let entries = list(&glossary["entries"], "glossary entries");
    assert_eq!(entries.len(), 12, "{HARD_GLOSSARY} has 12 entries");

    let imported = import_datactx(&copy, &work.join("g.db"));
    let show = &imported.show;
    let exported = &imported.exported;

    // Relationships: the two verdicts approved, every other one inferred.
    let decided_at = &generated.schema["generatedAt"];
    let (rejected_from, rejected_to) = rejected_key.split_once("->").unwrap();
    let split = |side: &str| {
        let (table, column) = side.split_once('.').unwrap();
        json!({"table": table, "column": column})
    };
    let mut expected: BTreeMap<String, Value> = curated
        .iter()
        .map(|(key, relationship)| (key.clone(), undecided(relationship)))
        .collect();
    let mut accepted_shown = undecided(accepted);
    accepted_shown["status"] = json!("approved");
    accepted_shown["decision"] = json!("accepted");
    accepted_shown["decidedBy"] = json!(VERDICTS_RECORDER);
    accepted_shown["decidedAt"] = canonical(decided_at);
    expected.insert(accepted_key.to_owned(), accepted_shown);
    expected.insert(
        rejected_key.to_owned(),
        canonical(&json!({
            "from": split(rejected_from),
            "to": split(rejected_to),
            "confidence": null,
            "cardinality": null,
            "status": "approved",
            "decision": "rejected",
            "decidedBy": VERDICTS_RECORDER,
            "decidedAt": decided_at,
        })),
    );
    assert_eq!(
        shown_relationships(show),
        expected,
        "the relationships of graph show"
    );
    assert_eq!(
        shown_entities(show),
        oracle_entities(&generated),
        "the entities of graph show"
    );
    assert_node_provenance(exported, &generated, &curated.keys().cloned().collect());

    // The decisions of the export: both recorded by verdicts.json, and the
    // rejected relationship, known only by its key, imported from it.
    let decisions = list(&exported["decisions"], "export decisions");
    let by_key: BTreeMap<&str, (&Value, &Value)> = decisions
        .iter()
        .map(|decision| {
            (
                string(&decision["key"], "decision key"),
                (&decision["verdict"], &decision["recordedBy"]),
            )
        })
        .collect();
    assert_eq!(by_key.len(), decisions.len(), "one decision per key");
    assert_eq!(
        by_key,
        BTreeMap::from([
            (
                accepted_key,
                (&json!("accepted"), &json!(VERDICTS_RECORDER))
            ),
            (
                rejected_key,
                (&json!("rejected"), &json!(VERDICTS_RECORDER))
            ),
        ]),
        "the decisions of the export"
    );
    let rejected_decision = decisions
        .iter()
        .find(|decision| decision["key"] == rejected_key)
        .unwrap();
    assert_eq!(
        rejected_decision["node"]["properties"]["importedFrom"],
        json!({"file": "verdicts.json", "generatedAt": null}),
        "importedFrom of the rejected relationship"
    );

    // The glossary terms of the export: generated, with their source and file.
    let terms: Vec<&Value> = list(&exported["items"], "export items")
        .iter()
        .filter(|item| item["kind"] == "glossary-term")
        .collect();
    let mut term_names: Vec<&str> = terms
        .iter()
        .map(|term| string(&term["properties"]["term"], "term"))
        .collect();
    term_names.sort_unstable();
    let mut entry_names: Vec<&str> = entries
        .iter()
        .map(|entry| string(&entry["term"], "glossary term").trim())
        .collect();
    entry_names.sort_unstable();
    assert_eq!(
        term_names, entry_names,
        "one glossary term per glossary entry"
    );
    for term in terms {
        let id = &term["id"];
        assert_eq!(term["status"], "generated", "status of {id}");
        assert_eq!(
            term["properties"]["provenance"]["source"], "finance-glossary.md",
            "provenance.source of {id}"
        );
        assert_eq!(
            canonical(&term["properties"]["importedFrom"]),
            canonical(&imported_from("glossary.json", &glossary)),
            "importedFrom of {id}"
        );
    }

    // A term-embeddings.json of arbitrary content is never read.
    fs::write(
        datactx.join("term-embeddings.json"),
        "{ arbitrary, not JSON\n",
    )
    .unwrap();
    let with_embeddings = import_datactx(&copy, &work.join("g-embeddings.db"));
    assert_eq!(
        with_embeddings.export_output, imported.export_output,
        "the export with term-embeddings.json"
    );
    assert_eq!(
        with_embeddings.show_output, imported.show_output,
        "graph show with term-embeddings.json"
    );
}
