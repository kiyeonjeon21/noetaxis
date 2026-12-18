//! End-to-end acceptance test: the whole Phase 3 scenario on
//! `evals/dataset-hard`, run with the `noetaxis` binary and compared with the
//! `.datactx` folder the TypeScript oracle (QueryPad) wrote for it.
//!
//! This is the port of `test/parity/acceptance.test.ts`, which ran the
//! oracle's `inspect` live.
//! The oracle side is the committed folder
//! `tests/fixtures/querypad-final/dataset-hard-curated/`, captured from the
//! oracle's own code at commit 01473a87b16403848faa530d65523ca6307c5927 (tag
//! `querypad-final`) and never regenerated; its README says exactly how it
//! was produced.
//!
//! The sources are the top-level non-hidden regular files of
//! `evals/dataset-hard`, read from the directory at test time, sorted, and
//! passed by absolute path.
//! The built binary, run for every step, writes its graph files only into a
//! directory under `CARGO_TARGET_TMPDIR`:
//!
//! - (a) `profile <files>` profiles one table per file, named by the file's
//!   stem;
//! - (b) `discover <files> --graph <tmp>/g.db` records at least two
//!   relationships into a new graph file;
//! - (c) of the keys discover printed, the first and the last in sorted order
//!   are accepted with `graph accept` and rejected with `graph reject`; they
//!   must be the two keys the captured verdicts.json decides, so a change in
//!   discovery fails here instead of silently testing another pair;
//! - (d) a second `discover --graph` on the same graph raises the revision of
//!   `graph show`, both decided relationships stay approved with their
//!   decisions, and every other relationship is not approved and undecided;
//! - (e) the captured folder, which `inspect` wrote with a verdicts.json of
//!   the same two decisions, imported with `graph import-datactx` into a new
//!   graph file from a copy laid out as `<tmp>/dataset-hard/.datactx/`, has
//!   the same relationship keys, and the same status and decision per key,
//!   as the discovered graph of (d);
//! - (f) `graph export` of the discovered graph, imported with `graph import`
//!   into a new graph file, exports the same bytes and shows the same bytes
//!   in `graph show`, and so does the imported graph of (e).
//!
//! The listing and the bytes of `evals/dataset-hard` are the same before and
//! after the test, which creates no `.datactx` folder there.
//!
//! How to read a failure: each assertion names the step and the key at fault.
//! A failure at (c) means discovery now sorts another pair first or last: the
//! captured folder decides the pair the oracle saw, so the expectation here
//! changes with a reason, never the captured folder.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The captured folder `inspect` wrote with the two verdicts.
const CURATED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/querypad-final/dataset-hard-curated"
);

const DATASET: &str = "evals/dataset-hard";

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
        .join("querypad-acceptance")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The top-level non-hidden regular files of the dataset, sorted by name.
fn data_files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "{DATASET} has data files");
    names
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

/// The `key` of every relationship of a `discover` or `graph show` document,
/// in order.
fn relationship_keys(document: &Value, what: &str) -> Vec<String> {
    list(&document["relationships"], what)
        .iter()
        .map(|relationship| string(&relationship["key"], what).to_owned())
        .collect()
}

/// The status and decision of every relationship of a `graph show` document,
/// by key, each listed once.
fn knowledge_by_key(show: &Value, what: &str) -> BTreeMap<String, Value> {
    let mut knowledge = BTreeMap::new();
    for relationship in list(&show["relationships"], what) {
        let key = string(&relationship["key"], what).to_owned();
        let state = json!({"status": relationship["status"], "decision": relationship["decision"]});
        assert!(
            knowledge.insert(key.clone(), state).is_none(),
            "{what} lists {key} more than once"
        );
    }
    knowledge
}

fn show(graph: &Path) -> String {
    noetaxis(&["graph", "show", "--graph", path_arg(graph)])
}

fn revision_of(show: &Value, what: &str) -> u64 {
    show["revision"]
        .as_u64()
        .unwrap_or_else(|| panic!("the revision of {what} is not a number: {show}"))
}

/// Exports `graph` into the file `document`, imports it into the new graph
/// file `restored`, and asserts that `restored` exports and shows the same
/// bytes as `graph`.
fn assert_round_trip(graph: &Path, document: &Path, restored: &Path) {
    let name = graph.file_name().unwrap().to_string_lossy();
    let exported = noetaxis(&["graph", "export", "--graph", path_arg(graph)]);
    parse_document(&exported, &format!("graph export of {name}"));
    fs::write(document, &exported).unwrap();
    assert!(
        !restored.exists(),
        "{} does not exist yet",
        restored.display()
    );
    noetaxis(&[
        "graph",
        "import",
        path_arg(document),
        "--graph",
        path_arg(restored),
    ]);
    assert_eq!(
        noetaxis(&["graph", "export", "--graph", path_arg(restored)]),
        exported,
        "graph export after the round trip of {name}"
    );
    assert_eq!(
        show(restored),
        show(graph),
        "graph show after the round trip of {name}"
    );
}

#[test]
fn profile_discover_decide_rerun_import_the_oracle_datactx_and_round_trip_on_evals_dataset_hard() {
    let dataset = Path::new(ROOT).join(DATASET);
    let datactx_before = dataset.join(".datactx").exists();
    let dataset_before = tree(&dataset);
    let names = data_files(&dataset);
    let sources: Vec<String> = names
        .iter()
        .map(|name| path_arg(&dataset.join(name)).to_owned())
        .collect();
    let source_args: Vec<&str> = sources.iter().map(String::as_str).collect();
    let work = scratch("scenario");

    // (a) profile: one table per source file, named by its stem.
    let mut args = vec!["profile"];
    args.extend(&source_args);
    let profile = parse_document(&noetaxis(&args), "profile");
    let table_names: Vec<&str> = list(&profile["tables"], "profile tables")
        .iter()
        .map(|table| string(&table["tableName"], "tableName"))
        .collect();
    let stems: BTreeSet<&str> = names
        .iter()
        .map(|name| Path::new(name).file_stem().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(
        table_names.iter().copied().collect::<BTreeSet<_>>(),
        stems,
        "the tables of profile are the file stems"
    );
    assert_eq!(
        table_names.len(),
        names.len(),
        "profile lists each table once"
    );

    // (b) discover into a new graph file.
    let graph = work.join("g.db");
    assert!(!graph.exists(), "{} does not exist yet", graph.display());
    let mut args = vec!["discover"];
    args.extend(&source_args);
    args.extend(["--graph", path_arg(&graph)]);
    let discovered = relationship_keys(&parse_document(&noetaxis(&args), "discover"), "discover");
    assert!(
        discovered.len() >= 2,
        "discover found at least two relationships on {DATASET}"
    );
    let mut sorted_keys = discovered.clone();
    sorted_keys.sort();
    sorted_keys.dedup();
    assert_eq!(
        sorted_keys.len(),
        discovered.len(),
        "discover lists each key once"
    );

    // (c) accept the first key and reject the last, which must be the two
    // keys the captured verdicts.json decides.
    let accepted_key = sorted_keys[0].as_str();
    let rejected_key = sorted_keys[sorted_keys.len() - 1].as_str();
    let verdicts: Value = serde_json::from_str(
        &fs::read_to_string(Path::new(CURATED).join("verdicts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        verdicts,
        json!({
            "verdicts": {accepted_key: "accepted", rejected_key: "rejected"},
            "overrides": [],
        }),
        "the captured verdicts.json decides the first and the last key discover printed"
    );
    noetaxis(&["graph", "accept", accepted_key, "--graph", path_arg(&graph)]);
    noetaxis(&["graph", "reject", rejected_key, "--graph", path_arg(&graph)]);

    // (d) a second discover keeps both decisions and records a new revision.
    let revision_before = revision_of(
        &parse_document(&show(&graph), "graph show"),
        "graph show before the re-run",
    );
    noetaxis(&args);
    let discovered_show = parse_document(&show(&graph), "graph show");
    assert!(
        revision_of(&discovered_show, "graph show after the re-run") > revision_before,
        "the second discover raised the revision"
    );
    let discovered_knowledge =
        knowledge_by_key(&discovered_show, "graph show of the discovered graph");
    assert_eq!(
        discovered_knowledge.get(accepted_key),
        Some(&json!({"status": "approved", "decision": "accepted"})),
        "the accepted {accepted_key} after the re-run"
    );
    assert_eq!(
        discovered_knowledge.get(rejected_key),
        Some(&json!({"status": "approved", "decision": "rejected"})),
        "the rejected {rejected_key} after the re-run"
    );
    for (key, knowledge) in &discovered_knowledge {
        if key == accepted_key || key == rejected_key {
            continue;
        }
        assert_ne!(
            knowledge["status"], "approved",
            "the status of the undecided {key}"
        );
        assert_eq!(
            knowledge["decision"],
            Value::Null,
            "the decision of the undecided {key}"
        );
    }

    // (e) the oracle's .datactx, with the same two verdicts, imported into a
    // new graph.
    let copy = work.join("dataset-hard");
    let datactx = copy.join(".datactx");
    fs::create_dir_all(&datactx).unwrap();
    for name in &names {
        fs::copy(dataset.join(name), copy.join(name)).unwrap();
    }
    for entry in fs::read_dir(CURATED).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), datactx.join(entry.file_name())).unwrap();
    }
    let imported = work.join("i.db");
    assert!(
        !imported.exists(),
        "{} does not exist yet",
        imported.display()
    );
    noetaxis(&[
        "graph",
        "import-datactx",
        path_arg(&datactx),
        "--graph",
        path_arg(&imported),
    ]);
    let imported_knowledge = knowledge_by_key(
        &parse_document(&show(&imported), "graph show"),
        "graph show of the imported graph",
    );
    assert_eq!(
        imported_knowledge.keys().collect::<BTreeSet<_>>(),
        discovered_knowledge.keys().collect::<BTreeSet<_>>(),
        "the relationship keys of the imported and the discovered graph"
    );
    assert_eq!(
        imported_knowledge, discovered_knowledge,
        "the status and decision per key of the imported and the discovered graph"
    );

    // (f) export, import into an empty graph, and get the same bytes back.
    assert_round_trip(&graph, &work.join("g.json"), &work.join("r.db"));
    assert_round_trip(&imported, &work.join("i.json"), &work.join("ri.db"));

    // The dataset is unchanged, and the test made no .datactx folder in it.
    assert_eq!(
        dataset.join(".datactx").exists(),
        datactx_before,
        "the test made no .datactx folder in {DATASET}"
    );
    assert_eq!(
        tree(&dataset),
        dataset_before,
        "the test changed nothing in {DATASET}"
    );
}
