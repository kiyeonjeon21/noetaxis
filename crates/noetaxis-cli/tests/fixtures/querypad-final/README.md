# The captured output of the TypeScript oracle

This folder holds what the TypeScript implementation, QueryPad, the reference implementation and migration oracle of the Rust core, produced for the committed datasets.
It was captured once, from `main` at commit 01473a87b16403848faa530d65523ca6307c5927 (tag `querypad-final`), with the oracle's own code at that commit.
It lets the Rust tests keep proving what `test/parity/rust-parity.test.ts`, `test/parity/datactx-import.test.ts` and `test/parity/acceptance.test.ts` proved by running the oracle live, after the TypeScript implementation is removed from the repository.

The tests that read it:

- `tests/querypad_parity.rs` - the port of `rust-parity.test.ts`: `noetaxis schema`, `query`, `profile`, `discover` and `model` against `data-queries.json` and the `schema.json`, `relationships.json` and `semantic-model.json` of `data/`, `dataset/` and `dataset-hard/`.
- `tests/querypad_import.rs` - the port of `datactx-import.test.ts`: `noetaxis graph import-datactx`, `graph show` and `graph export` on copies of the four folders.
- `tests/querypad_acceptance.rs` - the port of `acceptance.test.ts`: the Phase 3 scenario on `evals/dataset-hard`, compared with the import of a copy of `dataset-hard-curated/`.

## Do not edit or regenerate

These files are the oracle's output, not expectations someone wrote.
The oracle no longer runs, so a file edited or regenerated here can never be checked against it again, and the tests would then measure the Rust code against itself.

- Never edit a captured file of this folder, never regenerate one, and never add one.
- A legitimate change in what the Rust code prints is handled in the test that reads it: a new entry of `INTENDED_DIFFERENCES` in `tests/querypad_parity.rs`, or a changed expectation in the test, each with its reason.
- Tests only read these files; every copy, graph file and document they make lives under `CARGO_TARGET_TMPDIR`.

## What each file is and how it was produced

### `data/`, `dataset/` and `dataset-hard/`

The exact files the oracle's `inspect` wrote into `<copy>/.datactx/`, where `<copy>` was a new directory holding a copy of the top-level data files of, in order, `fixtures/data`, `evals/dataset` and `evals/dataset-hard`:

- `schema.json` - `{"generatedAt", "tables"}`, the table profiles of `profileTable`, one per table the oracle loaded, in the order it loaded them, each with its own `generatedAt`.
- `relationships.json` - `{"generatedAt", "relationships"}`, the relationships of `discoverRelationships`, in the oracle's order: by confidence, and among equal confidences in its insertion order.
- `semantic-model.json` - the model of `buildSemanticModel` over the loaded table names, those relationships in that order and those profiles, with its `generatedAt`.
- `semantic-model.yaml` and `inspect-summary.md` - the YAML rendering of the same model and the summary `inspect` writes; no test reads them, and the import never opens them.

No verdicts.json or glossary.json was present, so no curation applied.

### `dataset-hard-curated/`

The same for `evals/dataset-hard`, with curation, as `datactx-import.test.ts` and `acceptance.test.ts` did it:

1. A new copy of the top-level data files of `evals/dataset-hard` was made, and `verdicts.json` was written into its `.datactx/` before `inspect` ran:
   `{"verdicts": {"acct.cust_id->cust_master.id": "accepted", "tkt.cust_id->cust_master.id": "rejected"}, "overrides": []}`.
   The two keys are the first and the last of the sorted keys the oracle inferred for `evals/dataset-hard` (those of `dataset-hard/relationships.json`), as `datactx-import.test.ts` picks them.
2. The oracle's `inspect` ran on that copy, applied the verdicts and wrote `schema.json`, `relationships.json` (without the rejected key), `semantic-model.json`, `semantic-model.yaml` and `inspect-summary.md` beside `verdicts.json`.
3. After `inspect`, the committed `evals/glossary-hard.json` was copied unchanged as `glossary.json`.

### `data-queries.json`

What the oracle's DuckDB engine gave for `fixtures/data`, in its own process:

- `tables` - the tables `loadFolder` loaded from `fixtures/data`, in its order, each with its name and its columns' names and types.
- `queries` - for each of the six queries of `QUERIES` in `rust-parity.test.ts`, its name, SQL, whether it has an ORDER BY (`ordered`), and the columns and rows `db.query` returned.

Each value of a row is encoded as:

- `null` for NULL;
- a JSON string for text;
- `{"int": "<decimal string>"}` for an integer, a JavaScript `bigint`;
- `{"real": <number>}` for a double, a JavaScript `number`.

The `select version()` query of `rust-parity.test.ts` was not captured: it compared the DuckDB version each side reported live, which a capture cannot do.
