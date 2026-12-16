# ADR 0014: Knowledge status and revision semantics

Status: Accepted (2026-12-16)

## Context

[ADR 0013](0013-data-context-graph-model-and-storage.md) records discovery into a graph file as typed nodes and edges, one revision per recording run.
[master-prompt.md](../master-prompt.md) section 4.7 asks to distinguish observed facts, inferred relationships and user-approved knowledge, and section 6.6 asks for knowledge revision and conflict detection, and forbids untrusted database content, documents or LLM output to silently modify trusted memory.

The oracle's curation of joins is `verdicts.json`: a relationship key accepted or rejected, applied by `applyVerdicts` before the semantic model is built, every time the dataset is prepared ([ADR 0011](0011-semantic-layer-and-engine-evaluation.md)).
Its Rust port is `intelligence::apply_verdicts`, which drops every rejected relationship and upserts overrides; an accepted verdict changes nothing.
The graph has to keep a user's decision across runs that may find something else, and say so when the data contradicts it.

This record answers:

1. Which statuses exist, and which code writes each.
2. How anything becomes approved, and how that is proved.
3. How revisions are numbered, and what a later run may and may not change.
4. Which contradictions are conflicts, for which decisions.
5. What stale means and when it clears.
6. How decisions map to `apply_verdicts` and when they shape the model.
7. How a decision is changed.

## Alternatives

### Where a decision lives

#### A status updated in place on the relationship row

Deciding would rewrite the relationship's row of the latest revision.
The next run writes a new revision without it, so the decision would be lost or have to be copied forward by every run, and any write path that can update a row could approve one.
Rejected.

#### An append-only table of decisions beside the revisions

This is the chosen option.

### What approved says

#### Two statuses, accepted and rejected

A status per verdict would make the verdict visible in the status alone.
Both mean the same thing for trust, a user decided, and a rejected relationship is knowledge as much as an accepted one.
Rejected: there is one status, `approved`, and the `Decision` says which verdict.

#### One status and a decision

This is the chosen option.

### A decided relationship the data contradicts

#### The run overwrites or removes it

The new facts would replace the decision.
This is the silent modification of trusted memory that section 6.6 forbids.
Rejected.

#### The decision is invalidated

The relationship would fall back to declared or inferred.
A missing column can be a temporary state of a source, and the user would lose a decision they did not withdraw.
Rejected for this milestone.

#### It is kept, the conflict recorded and reported, and the relationship marked stale

This is the chosen option.

### Stale

#### A sixth status

A stale relationship would no longer be approved, so the single promotion path would gain a demotion path written by runs.
Rejected.

#### A marker derived from the conflicts of the latest revision

This is the chosen option.

### The overlap of an accepted relationship

#### The overlap discovery reports

Discovery drops an inferred pair whose overlap is under `OVERLAP_FLOOR`, so the pair whose overlap fell is exactly the one it no longer reports, and its overlap would be unknown.
Rejected as the only source.

#### The overlap discovery reports, and otherwise one statement measuring it

This is the chosen option.

### When a decision shapes the model

#### At once, by rewriting the latest revision's entities

The latest revision would no longer be what its run found.
Rejected.

#### At the next recording run, as verdicts shape the model at the next prepare in the oracle

This is the chosen option.

## Choice

### The five statuses

`graph::Status` has exactly five values:

| Status | Meaning | Written by |
| --- | --- | --- |
| `declared` | the source states it | a recording run: the source node; a table or column node that profiling could not measure, with a `profile` of `null`; a relationship of a declared foreign key and its `from-column` and `to-column` edges; the `contains` and `has-column` edges |
| `observed` | profiling measured it | a recording run: a profiled table or column node with its facts under `profile`; an observation node and its `about` edge |
| `inferred` | discovery or the semantic model derived it | a recording run: an inferred relationship and its two edges; entity, dimension and measure nodes and the `describes-table`, `has-dimension`, `has-measure`, `belongs-to`, `has-many` and `has-one` edges |
| `generated` | a generator wrote it | `GraphStore::record_glossary`: a glossary term node, whatever its `source` names, a language model included, with that source as its `provenance` |
| `approved` | a user decided on it | `GraphStore::decide` only, through the private function `approve` |

`GraphStore::ingest` stores items a caller supplies with the status the caller gives, which may be any status but `approved`.

### The single promotion path

`approved` is written in exactly one place: the private function `approve` in `crates/noetaxis-core/src/graph/store.rs`, which `GraphStore::decide` calls and nothing else does.
It appends a row to the `decisions` table with `status` `approved`, the verdict, who recorded it, when, the confidence, cardinality and signals the relationship had then, and the relationship node as it was.

Every other write path refuses `approved` before anything is written:

- `GraphStore::record_run`, `GraphStore::record_discovery` (after its run, before its write) and `GraphStore::ingest` refuse a node or an edge with status `approved`, a node that carries a `Decision` (accepted or rejected), and a node whose kind is not its identifier's, with `Error::GraphInput`; `ingest` checks every item before it writes any.
- `GraphStore::record_glossary` builds only `generated` nodes and checks them the same way.
- In the file, a `CHECK` constraint on the `status` column of `nodes`, `edges` and `items` and on `decisions.node_status` admits only `declared`, `observed`, `inferred` and `generated`; `decisions.status` admits only `approved`; and two triggers abort any update or delete of a decision.

Both an accepted and a rejected relationship are `approved`.
`GraphStore::view` shows every decided relationship with status `approved`, its latest `Decision`, and the confidence it had when decided and the properties of its node then, whatever later runs found; it appends a decided relationship the latest revision no longer holds after the other nodes.

The tests that prove it:

- `crates/noetaxis-core/tests/graph_store.rs` `only_the_decision_call_writes_approved` writes through every path but the decision, two runs, an ingest of a node and an edge, and a glossary whose term has the source `llm`, and finds nothing approved in the view and no `approved` row in `nodes`, `edges`, `items` or `decisions`; then submits items claiming `approved`, an accepted decision or a rejected decision, each after a valid item in the same `ingest` call, and runs claiming `approved` or a decision, and gets `Error::GraphInput` with the view, the latest revision and the rows unchanged; then the decision approves one accepted and one rejected relationship, and the only `approved` rows are those two decisions.
- The unit tests `graph::store::tests::a_node_claiming_approved_or_a_decision_is_refused` and `an_edge_claiming_approved_or_another_identifier_is_refused`.
- `crates/noetaxis-core/tests/graph_sqlite.rs` `the_sqlite_fixture_is_recorded_with_every_status` records the SQLite fixture and a glossary term of a language model and asserts the declared foreign keys `declared`, the inferred `Shipments.order_id->Orders.id` `inferred`, the profiled tables and columns and the composite-foreign-key observation `observed`, the entities, dimensions and measures `inferred`, the term `generated`, and no node or edge `approved`.
- `tests/graph_store.rs` `a_glossary_term_with_an_llm_source_is_generated` and `graph::record::tests::the_snapshot_holds_every_status_and_the_model_reads_back_equal`.

### Revisions

Revisions are numbered from 1, and each recording run, `record_run` or `record_discovery`, appends exactly one, numbered one above the highest, with its observation time to the millisecond.
A decision, an ingest and a glossary add no revision.
A run that fails writes no revision (ADR 0013, "WAL mode and atomic writes").

A later run may:

- add the next revision with every node and edge it found, the decided relationships included as their run found them, `declared` or `inferred` with that run's scores, or not at all;
- record conflicts for that revision, which set or clear the stale marker.

A later run may not:

- change or remove any earlier revision, any decision or any stored item;
- change how the view shows a decided relationship: its status, its decision, and the confidence, cardinality, signals and properties it had when decided.

The tests: `tests/graph_store.rs` `each_run_appends_one_revision_and_earlier_revisions_stay_readable` records three runs, asserts the numbers 1, 2 and 3 and reads back the first revision's relationships, one of which the third run no longer finds, also after reopening the file; `approved_item_survives_a_rerun_unchanged` rescores an accepted relationship with another confidence and cardinality and drops a rejected one in a second run, and the view shows both exactly as before; `crates/noetaxis-core/tests/graph_discovery.rs` `three_runs_keep_earlier_revisions_readable` does the same through real discovery of CSV files that change between runs.

### Deciding

`GraphStore::decide(key, verdict, recorded_by, at)` looks the `relationshipKey` up among the relationships of the latest revision and the relationships already decided.
A key that names none, or more than one (two schemas with the same bare table names give one key to two relationships), is refused with `Error::GraphInput` naming the key, and nothing is written.
The CLI's `graph accept` and `graph reject` record `recorded_by` `cli` and the current time, and print the refusal as one `error:` line with exit status 1.
The tests: `tests/graph_store.rs` `deciding_an_unknown_key_is_refused_and_changes_nothing` and the CLI test `a_key_that_names_no_relationship_is_refused_and_the_graph_is_unchanged`.

### Conflicts

`graph::record::conflict_candidates` checks every decided relationship against a run, with its latest verdict:

- `endpoint-missing`, for an accepted or a rejected relationship, when its from or to table is not among the run's tables or that table has no such column.
  A rejected relationship whose endpoint disappeared is therefore a conflict too: the user's decision is about columns the source no longer has.
- `overlap-below-floor`, for an accepted relationship with both endpoints present, when its value overlap is under `OVERLAP_FLOOR` (0.5).
  The overlap is the one this run's discovery measured when it reports the same column pair, and otherwise one statement of `intelligence::measure_value_overlap`, written in the connection's dialect and reading the table or the sample each side's profile describes.
  When either endpoint has no profile, such as a table the role may not read, no overlap is measured and there is no overlap conflict.
  A rejected relationship whose overlap is low is no conflict, since the data agrees with the user.
- Nothing else: an approved relationship that is merely no longer inferred, such as one discovery stopped reporting while its overlap is still at least the floor, gets no conflict and stays as decided.

At most one conflict per relationship per revision is recorded, and `endpoint-missing` is checked first.
The store keeps only the candidates of decided relationships and only `overlap-below-floor` of accepted ones, writes each as a row of `conflicts` keyed by relationship and revision, with the measured overlap, and returns them in `RecordOutcome::conflicts`, each with its relationship node, its `relationshipKey`, its reason and its revision.
The CLI writes each as one line `conflict: <key>: <reason>` on stderr after the document, and the exit status stays 0.

The tests: `tests/graph_discovery.rs` `rerun_reports_a_conflict_when_an_endpoint_column_is_gone` and `rerun_reports_a_conflict_when_the_overlap_falls_under_the_floor` (two of six distinct values still match, an overlap of 1/3 that discovery no longer reports), which each assert the returned conflict, the relationship still `approved` with its accepted decision and one decision row, and the stale marker; `tests/graph_store.rs` `conflicts_are_recorded_for_decided_relationships_and_mark_them_stale`, which also shows the candidates of an undecided relationship and the overlap candidate of a rejected one dropped; the unit tests `graph::record::tests::a_missing_endpoint_column_or_table_is_a_conflict`, `an_accepted_overlap_under_the_floor_is_a_conflict`, `a_rejected_relationship_with_a_missing_endpoint_is_a_conflict_and_a_low_overlap_is_not` and `an_approved_relationship_no_longer_inferred_that_still_overlaps_is_no_conflict`; and the CLI test `a_removed_column_is_a_conflict_and_the_accepted_relationship_stays_stale`, which reads the stderr line and the `show` document.

### Stale

Stale is a marker, not a status.
A decided relationship is stale when the latest revision recorded a conflict for it (`GraphView::is_stale`).
A later run that finds no conflict for it clears the marker; the conflict stays in the history of its revision, which `GraphStore::conflicts` returns and `graph show` lists under `conflicts` for each relationship.
A stale relationship keeps status `approved` and its decision.
`conflicts_are_recorded_for_decided_relationships_and_mark_them_stale` shows the marker cleared by a third run and the history kept.

### Mapping to `apply_verdicts`

A recording run (`graph::record::observe`) follows the order of `intelligence::prepare`: it profiles the tables, discovers their relationships, applies a `VerdictsDocument` built from the latest decision of every decided relationship, by `relationshipKey`, with no override, through `apply_verdicts`, and builds the semantic model from the result with `build_semantic_model`.
A rejected relationship therefore gives no association to the recorded entities, and its columns are no longer keys; an accepted one is kept as discovery found it.
`GraphStore::verdicts` returns the same document.

The raw relationships of the revision are those discovery found before the verdicts, so a rejected relationship still has its node in the revision, and the view shows it as `approved` with its decision.

A decision shapes the recorded entities at the next recording run, as a `verdicts.json` change shapes the oracle's model at its next `prepareDataset`.
Until then, the latest revision's entities, which `graph show` prints and `GraphView::semantic_model` rebuilds, are those of the run before the decision.

The test `tests/graph_discovery.rs` `decisions_follow_apply_verdicts` records `evals/dataset-hard`, accepts `inv.acct_id->acct.id`, rejects `inv_staging.acct_id->acct.id`, records again, and asserts that the model rebuilt from the graph equals the model `apply_verdicts` and `build_semantic_model` give for the equivalent verdicts document, that `Acct` no longer has `InvStaging` among `hasOne` while the first revision's `Acct` still has it, and that the raw relationships of the second revision hold both decided ones as `inferred`.
The CLI test `recorded_decisions_survive_a_second_recording_run_on_the_hard_dataset` runs the same flow with the built binary and reads it from `graph show`.

### Changing a decision

A decision is changed only by a later explicit decision on the same key, `graph accept` or `graph reject`, also for a relationship the latest revision no longer holds.
The new decision is appended with the facts the latest revision gives the relationship, or, when the latest revision no longer holds it, the facts the earlier decision kept; the latest one counts, and every earlier one stays in `GraphStore::decisions`.
`approved_item_survives_a_rerun_unchanged` rejects a relationship, records a run that no longer finds it, accepts it, and finds three decisions and the accepted verdict in the view.

## Trade-offs

A single promotion path makes trust auditable in one function and one table, at the cost of a second read path: the view overlays the decisions on the latest revision instead of reading one table.

Keeping a contradicted decision keeps the user's knowledge, at the cost of a graph that can show an approved relationship between columns the source no longer has; the stale marker and the stderr line are what tell the user.

Measuring the overlap of an accepted pair discovery no longer reports costs one more statement per such pair on every recording run.

Applying decisions at the next run keeps every revision equal to what its run found, at the cost of entities that lag a decision until the next recording run.

## Limitations

- Decisions exist only for relationships; entities, measures and glossary terms cannot be approved, and knowledge does not expire.
- A decision cannot be withdrawn: once decided, a relationship stays `approved`, and only the verdict can change.
- Overrides, hand-written replacement relationships, have no command; the recorded model uses verdicts only.
- An accepted relationship that a run no longer discovers gives no association to that run's entities, because `apply_verdicts` keeps an accepted relationship only when discovery found it, as in the oracle; the relationship itself stays approved in the view.
- An accepted relationship whose endpoint has no profile in a run, such as a table the role may not read, is checked for a missing endpoint only, never for its overlap.
- `endpoint-missing` compares tables by their identifier, schema included, and columns by their exact name, so a renamed column is a missing endpoint.
- No test decides on a declared relationship; decisions, `endpoint-missing` and `overlap-below-floor` are tested on inferred relationships and on hand-built snapshots.

## Reversibility

Decisions and conflicts are tables of their own, so another status, a withdrawal or an expiry is a new migration step and a new write path; no existing row changes meaning.
Turning stale into a status would add a demotion path written by runs, which this record rejects; the conflicts table already holds what it would need.
Applying decisions at once instead of at the next run would rewrite how the view builds its entities, not the stored rows.

## Evidence

- [master-prompt.md](../master-prompt.md) sections 4.7 (observed, inferred and user-approved knowledge distinguished) and 6.6 (knowledge revision, conflict detection, no silent modification of trusted memory by untrusted content or LLM output).
- Code: `crates/noetaxis-core/src/graph.rs` (module documentation, "Statuses" and "Revisions, decisions and conflicts"), `src/graph/model.rs` (`Status`, `Decision`, `ConflictReason`, `GraphView::is_stale`), `src/graph/store.rs` (`MIGRATIONS`, `approve`, `refuse_promoted_node`, `refuse_promoted_edge`, `record_in`, `GraphStore::decide`, `GraphStore::view`, `GraphStore::verdicts`), `src/graph/record.rs` (`observe`, `conflict_candidates`), `src/intelligence/verdicts.rs` (`apply_verdicts`) and `src/intelligence/relationships.rs` (`measure_value_overlap`).
- The tests named in each section above, in `crates/noetaxis-core/tests/graph_store.rs` (feature `graph-store`), `tests/graph_discovery.rs` (features `duckdb` and `graph-store`), `tests/graph_sqlite.rs` (features `sqlite` and `graph-store`), the unit tests of `graph::record` and `graph::store`, and `crates/noetaxis-cli/tests/graph.rs`.

The test commands that run these tests are `cargo test -p noetaxis-core --no-default-features --features graph-store` and `cargo test --workspace`; their results belong to the verification of this milestone, not to this record.
