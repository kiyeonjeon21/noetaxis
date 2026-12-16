# ADR 0015: `.datactx` import and portable graph export

Status: Accepted (2026-12-16)

## Context

[ADR 0013](0013-data-context-graph-model-and-storage.md) records discovery into a graph file, and [ADR 0014](0014-knowledge-status-and-revision-semantics.md) gives each item a status and makes `approved` the product of one private function of the store.
Users of the TypeScript oracle already hold their curated knowledge in `.datactx` folders that its `inspect` writes: profiles, inferred relationships after their verdicts, a semantic model, their verdicts and a glossary ([datactx-format.md](../migration/datactx-format.md)).
Phase 3 asks that this knowledge reach the graph without rerunning discovery, with its provenance, and without letting a file that is not a user's decision produce approved knowledge.
It also asks for a graph that can leave its SQLite file in a portable, versioned and documented form and come back without loss.

This record answers:

1. Which files of a `.datactx` folder are read, which are required, and what each becomes in the graph: node kinds, statuses and provenance.
2. What a version means for files that have no version field.
3. How verdict keys absent from relationships.json, and overrides, are handled.
4. Which status glossary terms get, whatever their provenance says.
5. How imported verdicts and a portable decision history reach the single approval path of ADR 0014.
6. Which source the imported graph is bound to, and which times it records.
7. How the import stays all or nothing.
8. What the portable export is and how its import is checked.

## Alternatives

### How a folder is imported

#### Rerun discovery on the data files beside the folder

The graph would hold what the Rust engine finds today, not what the oracle found and the user curated, and a folder without its data files could not be imported.
Rejected: the import reads the JSON files only.

#### Import each file as ingested items outside the revisions

Items kept outside the revisions have no revision, so `graph show`, `GraphView::semantic_model` and traversal, which read the latest revision, would not see the imported tables, relationships and model.
Rejected.

#### Turn the files into one recording run, plus the verdicts and the glossary

The tables, columns, relationships and model become one `RunSnapshot` with the node identifiers, edge kinds and property shapes `graph::record` writes, so every reader works unchanged.
This is the chosen option.

### Where provenance lives

#### New columns or a new table for the file and its time

A schema change for every node and edge, for facts that only imported items have.
Rejected.

#### A property on every imported node and edge

This is the chosen option: `importedFrom`, `{"file", "generatedAt"}`.

### What happens to an approval claim outside verdicts.json

#### Ignore the key

An ignored `status` or `decision` hides from the user that the file claims something the graph will not record.
Rejected.

#### Refuse the file with the JSON path of the claim

This is the chosen option.

### A rejected verdict whose relationship `inspect` no longer lists

The oracle's `inspect` removes a rejected relationship from relationships.json, so the normal rejected verdict names a key the folder holds no facts for.

#### Drop the verdict

The user's rejection would be lost, and the next recording run would infer the relationship again as if nobody had decided.
Rejected.

#### Invent facts for it

A confidence or cardinality the oracle never wrote would be a silent fabrication.
Rejected.

#### Decide on a relationship node built from the key, without facts

This is the chosen option; it needs schema version 3, below.

### The portable format

#### A copy of the SQLite file

Not readable or diffable, tied to SQLite, and it would carry any future table unannounced.
Rejected.

#### One versioned JSON document built from the store's reads

This is the chosen option.

## Choice

### The files and what each becomes

The import reads five files by name and opens nothing else in the folder:

| File | Required | Becomes | Status | `importedFrom` |
| --- | --- | --- | --- | --- |
| `schema.json` | yes | the source node; per table a table node and its column nodes, with the oracle's profile facts under `profile`; `contains` and `has-column` edges | source `declared`; tables and columns `observed` | `{"file": "schema.json", "generatedAt": <its generatedAt>}` |
| `relationships.json` | yes | per relationship a relationship node, with provenance `inference`, and its `from-column` and `to-column` edges | `inferred` | `{"file": "relationships.json", "generatedAt": <its generatedAt>}` |
| `semantic-model.json` | yes | entity, dimension and measure nodes; `describes-table`, `has-dimension`, `has-measure`, `belongs-to`, `has-many` and `has-one` edges | `inferred` | `{"file": "semantic-model.json", "generatedAt": <its generatedAt>}` |
| `verdicts.json` | no | one decision per verdict; one relationship node per override that is not rejected | decisions `approved`; override relationships `inferred` | decisions recorded by `import:verdicts.json`; override and key-only nodes `{"file": "verdicts.json", "generatedAt": null}` |
| `glossary.json` | no | one glossary term node per entry, outside the revisions | `generated` | `{"file": "glossary.json", "generatedAt": <its generatedAt or null>}` |

Every table is in the schema `main`, as for every file source.
The profile facts take the shape `profile` prints, every statistic `exact`, since the oracle reads every row; a column's `nullable` and `ordinal` are `null`, since schema.json does not state them, and `distinctCount` stays `null` where the oracle wrote `null`.
Each edge carries the `importedFrom` of the node it starts at.

`importedFrom` is stored in the properties of each node and edge row, and in the node a decision keeps; a decision's provenance is its `recorded_by`, `import:verdicts.json`.
`graph show` prints a decision's provenance as `decidedBy`, and the portable export prints every property, `importedFrom` included, of every node, edge, item and decided node ([graph-export-format.md](../graph-export-format.md)).

`term-embeddings.json`, `semantic-model.yaml`, `inspect-summary.md`, `okf/` and `evals/` are derived from the five files or are reports, and are not imported: the import never opens them, so their presence, absence or content changes nothing.

### Validation

Each file is parsed from its text by a pure function of `graph::datactx`, which returns `Error::Config` with the JSON path at fault, and `graph::datactx::parse_files` names the file.
The required files are validated first, in the order schema.json, relationships.json, semantic-model.json, then verdicts.json and glossary.json when present; then `graph::datactx::build_import` checks the references between files.
A file is refused for invalid JSON, a value of the wrong type, a missing required key, a relationship naming a table or column schema.json does not hold, an entity naming a table it does not hold, a dimension or measure naming a column that table does not have, an association naming no entity of the model, and a verdict key that is not `from_table.from_column->to_table.to_column`; a reference error names the referencing file and its path.
Other unknown keys are ignored, so the `note` of `evals/glossary-hard.json` and a missing `applied` pass; verdicts.json is the exception, read strictly by `intelligence::parse_verdicts` as before.
The CLI prints a refusal as one line, `error: <file>: <json path>: <reason>`, with exit status 1, and a folder missing a required file the same way, naming the file.

### Versions

The `.datactx` files have no version field.
A top-level `version`, `schemaVersion` or `formatVersion` key in any of the five files therefore declares a version this build cannot know, and is refused as an unsupported version, with the value found, at `$.<key>`.
A file without such a key is read as the format [datactx-format.md](../migration/datactx-format.md) describes.

### Approval claims

A `status`, `decision` or `verdict` key on any item of schema.json, relationships.json, semantic-model.json or glossary.json (a table, a column, a relationship, an entity, a dimension, a measure or a glossary entry) is refused as an approval claim, with its JSON path, whatever its value.
Only verdicts.json produces approved knowledge.

### Verdicts and overrides

Each verdict, in key order, is appended as one decision through the private `approve`:

- a key that names a relationship of the new revision, or one already decided, decides on that node, with the confidence, cardinality and signals it has;
- a key that names none, the normal case for a rejected verdict after `inspect`, decides on a relationship node built from the key, split once at `->` and each side at its first `.`, `inferred`, with the properties `key`, `from`, `to`, `kind` and `importedFrom`, and no confidence, cardinality or signals;
- a key that names more than one relationship is refused, as `GraphStore::decide` refuses it.

The decided relationship then shows as `approved` with its decision, accepted or rejected, whether or not relationships.json lists it.
A relationship without a verdict stays `inferred`.

Overrides are applied as steps 3 and 4 of the oracle's `applyVerdicts`: each override whose key is not rejected is upserted by key into the imported relationships, replacing the relationship of the same key in place or appended, `inferred`, with provenance `override`.
On a folder `inspect` curated this changes nothing, since `inspect` already applied them; a relationship of relationships.json whose key is rejected is kept in the revision as found, and its decision shows it rejected.

### The single approval path

ADR 0014's single promotion path stays: `approve` is the only writer of `status` `approved`, and it gains two callers, each an explicit user command.

- `GraphStore::import_datactx`, run by `noetaxis graph import-datactx`, records the verdicts the user wrote in verdicts.json, recorded by `import:verdicts.json`.
- The import of a portable document, run by `noetaxis graph import`, replays the decision history the document holds, in order, each with its recorded-by and time.

No other part of either import writes `approved`: the snapshot and the glossary terms pass the same refusal of `approved` and of decisions as `record_run` and `record_glossary`, before anything is written, and the file's `CHECK` constraints still refuse `approved` outside the decisions table.

This amends ADR 0014 in two points.
Schema version 3 rebuilds the decisions table so that a decision's confidence, cardinality and signals may be `null`, all three together; `GraphStore::decide` still refuses a relationship without them, so only an import writes a decision without facts.
`approve` is called by `decide`, `import_datactx` and the portable import, instead of `decide` alone.

### Glossary terms

Every entry of glossary.json becomes a glossary term node with status `generated`, whatever its `source` names.
Its `provenance.source` keeps the entry's `source`, such as `finance-glossary.md`, and its `importedFrom` names glossary.json.
A provenance that says otherwise, such as a `source` naming a person, a reviewed document or an approval, never yields `approved`: a glossary term is a generator's output until a user decides on it, and decisions exist only for relationships ([ADR 0014](0014-knowledge-status-and-revision-semantics.md), Limitations).
A term replaces the stored term of the same name, as `record_glossary` does.

### Source binding

The import is bound to a source the caller names; `noetaxis graph import-datactx` takes `--source <NAME>`, by default the name of the resolved directory that holds the `.datactx` folder.
Into an empty graph the import binds the graph to that source; into a graph bound to the same source it appends a revision; into a graph bound to another source it is refused by the rule of ADR 0013, naming both, and nothing is written.

### Times

The import reads no clock, so the same folder gives the same graph.
The revision is observed at schema.json's `generatedAt`, and every imported decision is decided at that time.
A relationship of relationships.json has that file's `generatedAt` as its `observedAt`, and an override the revision's time.
A glossary term is recorded at glossary.json's `generatedAt`, or at the revision's time when the file has none; the committed `evals/glossary-hard.json` has `generatedAt` 0.

### One transaction

Every file is parsed and every reference checked before the graph file is opened or created.
`GraphStore::import_datactx` then refuses a snapshot or glossary term claiming `approved` and, in one immediate transaction, records the revision, appends the decisions and stores the glossary terms, and commits.
Any failure, including one after the revision and some decisions are written, rolls the whole import back: no revision, decision, item or glossary term of it remains.
The import writes nothing into the imported folder.

### The portable export

`noetaxis graph export --graph <FILE>` writes one JSON document on stdout, with `"format": "noetaxis-graph"`, `formatVersion` 1 and `graphSchemaVersion` equal to `GRAPH_SCHEMA_VERSION` (3), the bound source, every revision with its nodes, edges and conflicts, the decision history with the node as decided, and the items.
It is built from structs serialized in declaration order, so the same graph gives the same bytes.
`noetaxis graph import <FILE> --graph <FILE>` validates the whole document, requires an empty graph (no source, revision, decision or item; it never merges), and writes it in one transaction, the decisions through `approve` in order.
A document with an unknown `formatVersion`, a `graphSchemaVersion` other than the build's, or a node, edge or item with status `approved` outside the decision history is refused.
[graph-export-format.md](../graph-export-format.md) documents every section and field.

## Trade-offs

Reusing the shapes of a recording run means an imported graph and a discovered graph read the same, at the cost of facts the oracle does not write, such as a column's nullability and ordinal, being `null`.

A decision without facts keeps a rejection the oracle already applied, at the cost of a relationship in `graph show` with a `null` confidence and cardinality, sorted after every scored one.

Refusing a version field and approval claims, rather than ignoring them, can refuse a folder a later oracle writes, at the cost of a clear error instead of a silent misreading.

A clock-free import is reproducible, at the cost of revision and decision times that are the oracle's, not the moment of the import.

## Limitations

- An import measures nothing, so it records no conflict; a decided relationship whose endpoint schema.json no longer holds is not marked stale by an import, only by a later recording run.
- `graph accept` and `graph reject` refuse a relationship known only by its key, since it has no facts to decide on; another import of a verdicts.json is the way to change such a decision.
- Overrides naming a table or column schema.json does not hold are refused, where the oracle keeps them in its curated list and its model then ignores them.
- schema.json's per-table `generatedAt` and glossary.json's `applied` are not kept.
- The glossary is not merged into the imported model, as `inspect` does not merge it; the terms are stored beside the revision.
- A portable document is imported only into an empty graph; merging graphs, or graphs of different sources, is not supported.

## Reversibility

The import adds no table and no column: `importedFrom` is a property and an imported decision is an ordinary decision row, so dropping the import command leaves every graph readable.
Schema version 3 is a released migration step and stays; a build that never writes a decision without facts still reads one.
Accepting a version field once the oracle defines one is a parser change and a new row in this record.
The portable format carries its own `formatVersion`, so a later format is a new version the import accepts beside version 1.

## Evidence

- [datactx-format.md](../migration/datactx-format.md) for every file of a `.datactx` folder, its fields and the oracle's `applyVerdicts`.
- Code: `crates/noetaxis-core/src/graph/datactx.rs` (the parsers, `parse_files`, `build_import`, `keyed_relationship`, `importedFrom`), `src/graph/portable.rs` (the document, `to_json`, `parse` and `check`), `src/graph/store.rs` (`GraphStore::import_datactx`, `export_portable`, `import_portable`, `approve`, `relationship_with_key`, `MIGRATIONS` step 3), `src/graph/record.rs` (the property writers the import reuses) and the module documentation of `src/graph.rs`, "Importing a `.datactx` folder" and "The portable form"; in the CLI, `crates/noetaxis-cli/src/graph_import.rs`, which reads only the five files by name, and the help of the three commands in `src/main.rs`.
- Unit tests in `graph::datactx::tests`: `schema_json_refuses_a_wrong_shape_with_its_path`, `a_version_field_is_refused_in_every_file`, `an_approval_claim_is_refused_on_every_item_of_the_four_files`, `relationships_json_follows_its_field_rules`, `semantic_model_json_follows_its_field_rules`, `glossary_json_reads_the_committed_hard_glossary`, `glossary_json_defaults_and_refusals`, `parse_files_names_the_file_at_fault`, `the_import_maps_each_file_to_its_kinds_statuses_and_provenance`, `overrides_are_upserted_by_key_and_skipped_when_rejected`, `a_reference_another_file_does_not_hold_names_the_referencing_file` and `a_keyed_relationship_is_built_from_its_key_alone`.
- `crates/noetaxis-core/tests/graph_datactx.rs` (feature `graph-store`): `each_kind_gets_its_status_and_verdicts_become_decisions` (statuses per kind, an accepted key present and a rejected key absent, provenance, and `approved` only in the decisions table), `the_committed_hard_glossary_becomes_twelve_generated_terms`, `a_glossary_without_generated_at_is_recorded_at_the_revision_time`, `a_second_import_appends_a_revision_and_decides_on_the_decided_relationships`, `an_import_whose_last_step_fails_leaves_the_graph_unchanged` and `approval_claims_outside_verdicts_json_are_refused`.
- Unit tests in `graph::portable::tests`: `a_valid_document_is_read_and_written_back_to_the_same_bytes`, `an_empty_graph_is_a_document_without_source_or_content`, `floats_survive_a_write_and_a_read`, `invalid_json_and_a_wrong_shape_are_refused_with_their_path`, `an_unknown_format_or_version_is_refused_naming_found_and_supported`, `unknown_kinds_statuses_and_verdicts_are_refused`, `status_approved_outside_the_decision_history_is_refused`, `revision_numbers_must_run_from_one_in_order`, `conflicts_and_decisions_must_name_a_relationship_of_a_graph_with_revisions`, `inconsistent_identifiers_sources_and_items_are_refused` and `check_refuses_what_a_typed_graph_holds_wrongly`.
- `crates/noetaxis-core/tests/graph_portable.rs` (feature `graph-store`): `a_graph_round_trips_through_its_portable_form` (a graph with an imported folder, two revisions, conflicts, two decisions on one key and items, exported, imported into an empty graph and exported again to the same bytes), `an_empty_graph_round_trips`, `an_import_into_a_graph_that_holds_anything_is_refused_unchanged`, `a_document_claiming_approved_outside_the_decision_history_is_refused` and `a_failing_write_leaves_the_graph_empty`.
- Schema version 3: `crates/noetaxis-core/tests/graph_store.rs` `migrates_a_version_2_file_and_keeps_content`, the unit test `graph::traverse::tests::a_decided_relationship_shows_the_facts_of_its_decision_or_none`, and in the CLI `src/graph.rs` `tests::a_decided_relationship_without_facts_has_null_confidence_and_sorts_last` and `tests::an_undecided_relationship_without_facts_is_malformed`.
- `crates/noetaxis-cli/tests/graph_import.rs`, on hand-written folders and documents: `an_import_gives_each_kind_its_status_and_records_the_verdicts_with_provenance`, `the_committed_hard_glossary_becomes_twelve_generated_terms`, `a_truncated_glossary_after_valid_files_leaves_the_graph_unchanged`, `a_truncated_verdicts_file_after_valid_files_leaves_the_graph_unchanged`, `a_file_declaring_a_version_leaves_the_graph_unchanged`, `a_folder_missing_a_required_file_leaves_the_graph_unchanged`, `a_graph_bound_to_another_source_is_refused_unchanged`, `approval_claims_outside_verdicts_json_are_refused_and_create_no_graph`, `derived_files_beside_the_five_change_nothing`, `an_import_writes_nothing_into_the_folder_or_its_parent`, `two_imports_of_one_folder_into_new_graphs_print_the_same_bytes`, `an_imported_graph_with_two_revisions_and_its_decision_history_round_trips`, `a_discovered_graph_with_a_conflict_round_trips`, `the_export_carries_the_format_and_graph_schema_versions_of_the_build`, `a_document_that_is_refused_leaves_the_target_unchanged_or_uncreated`, `a_document_is_never_merged_into_a_graph_that_holds_anything`, `export_of_a_missing_graph_or_a_path_inside_a_datactx_folder_creates_nothing`, `a_folder_that_does_not_exist_is_an_error_naming_it`, `commands_without_their_arguments_are_usage_errors_that_create_nothing` and `help_of_the_three_commands_lists_the_output_form_and_exit_statuses`.
- `test/parity/datactx-import.test.ts`, against the oracle: for each of `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, "import-datactx: the oracle's .datactx of <dataset> imports with its relationships, entities and provenance", which runs the oracle's own `inspect` on a temporary copy and compares what the binary prints with the files it wrote; and "import-datactx: verdicts and the committed glossary on evals/dataset-hard become decisions and generated terms".
- ADR 0014's promotion tests, `only_the_decision_call_writes_approved` and the unit tests of `graph::store`, still hold.

The test commands are `cargo test -p noetaxis-core --no-default-features --features graph-store`, `cargo test --workspace` and `cargo build -p noetaxis-cli && node --import tsx --test test/parity/datactx-import.test.ts`; their results belong to the verification of this milestone, not to this record.
