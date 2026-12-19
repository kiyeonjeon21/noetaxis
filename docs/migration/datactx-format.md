# The `.datactx/` artifact format

> The implementation that wrote these folders was retired in [ADR 0026](../decisions/0026-retire-the-typescript-oracle.md), and its source is at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final).
> The format still matters: `noetaxis graph import-datactx` reads it.

This document specifies every file the QueryPad TypeScript reference implementation reads from or writes to a `.datactx/` directory.
It is the contract a reimplementation has to keep if existing artifact directories and user curation are to keep working.
Everything below was written from the source at commit `2df87ca9d6571fb5f14ea5fd952267b255374e15` and cross-checked against artifacts generated on 2026-12-15.

## How this was checked

The two committed sample datasets were copied into the run scratch directory, any copied `.datactx/` was deleted, and `inspect` was run on the copies:

```sh
cp -R fixtures/data <scratch>/fx
cp -R evals/dataset <scratch>/ev
rm -rf <scratch>/fx/.datactx <scratch>/ev/.datactx
npm run querypad -- inspect <scratch>/fx
npm run querypad -- inspect <scratch>/ev
```

Both runs wrote the same five files: `schema.json`, `relationships.json`, `semantic-model.yaml`, `semantic-model.json` and `inspect-summary.md`.
The key paths of each JSON file were listed with `jq '[paths]'` and compared with the TypeScript interfaces in `src/core/types/index.ts`, `src/core/types/discovery.ts`, `src/core/discovery/verdicts.ts`, `src/core/discovery/glossary.ts`, `src/core/discovery/term-catalog.ts` and `src/adapters/cli/artifacts.ts`.
Fields that the two small datasets never produce (for example `hasOne` entries, a `null` `distinctCount`, or glossary descriptions) are documented from those interfaces and from the code that fills them.
Edge cases of the curation merge that no test pins down were confirmed with a throwaway `tsx` probe script in the scratch directory, and are marked as such below.

What noetaxis imports from a `.datactx/` folder, and what each file becomes in the Data Context Graph, is recorded in [ADR 0015](../decisions/0015-datactx-import-and-portable-graph-export.md).
It reads `schema.json`, `relationships.json` and `semantic-model.json`, and `verdicts.json` and `glossary.json` when present, and never opens the derived files.

The in-repository folders were not inspected.
`fixtures/data/.datactx/` can already exist in a checkout, because the test `runEnrich builds the model, applies extracted terms, and writes glossary.json` in `test/glossary.test.ts` writes `fixtures/data/.datactx/glossary.json` into the working tree.
That file is curation, so it would change what `ask` and `mcp` derive for `fixtures/data`.

## Location rules

All paths come from `ARTIFACT_DIR = ".datactx"` in `src/adapters/cli/artifacts.ts`, joined onto a source's `outDir` (`src/adapters/cli/source.ts`, `resolveSource`).

| Command and source | Directory that holds `.datactx/` |
| --- | --- |
| `inspect`, `ask`, `mcp`, `enrich` on a folder | The folder itself: the positional folder argument, or the current directory when none is given; `--out` is ignored |
| `inspect`, `ask`, `mcp` with `--db <connection>` | `--out` when given, otherwise the positional folder argument when given, otherwise the current directory |
| `enrich --db <connection>` | `--out` when given, otherwise the current directory (every positional argument is a glossary document) |
| `explain`, `export-okf` | `--out` when given, otherwise the positional folder argument, otherwise the current directory |
| `eval engine`, `eval agent` | Reads no `.datactx/` at all (see the eval harness below); writes reports to `.datactx/evals/` under the current directory |

A folder source never writes outside its own folder.
An attached database is never written to: only the local `outDir` receives artifacts.
`.datactx/` is ignored by Git through the `.datactx/` pattern in the repository `.gitignore`, which matches at any depth.
`loadFolder` (`src/engine/duckdb/load.ts`) registers top-level regular files only, so the `.datactx/` directory inside a data folder is never loaded as a table.

## File overview

| File | Kind | Written by (command, function) | Read by |
| --- | --- | --- | --- |
| `schema.json` | Derived | `inspect`, `writeArtifacts` | `readArtifacts` in `prepareDataset` (`ask`, `mcp`) and in `runExplain` |
| `relationships.json` | Derived, already curated | `inspect`, `writeArtifacts` | `readArtifacts` in `prepareDataset` (`ask`, `mcp`) and in `runExplain` |
| `semantic-model.yaml` | Derived, for people and external agents | `inspect`, `writeArtifacts`; rewritten by `enrich --apply`, `writeSemanticModel` | No code path reads it |
| `semantic-model.json` | Derived | `inspect`, `writeArtifacts`; rewritten by `enrich --apply`, `writeSemanticModel` | `readSemanticModel` in `runExportOkf` (`export-okf`) |
| `inspect-summary.md` | Derived, for people and external agents | `inspect`, `writeArtifacts` (body from `buildSummary`) | No code path reads it |
| `term-embeddings.json` | Derived cache, optional | `inspect --embed`, `writeTermEmbeddings` | `readTermEmbeddings` in `runAsk` (`ask` only) |
| `verdicts.json` | Curation input | No code path writes it; a user or an agent authors it | `readVerdicts` in `runInspect`, `prepareDataset` (`ask`, `mcp`) and `runExplain` |
| `glossary.json` | Curation input | `enrich` (with or without `--apply`), `writeGlossary` | `readGlossary` in `prepareDataset` (`ask`, `mcp`) |
| `okf/` | Export | `export-okf`, `writeOkfBundle` | No code path reads it |
| `evals/` | Eval reports | `eval engine`, `eval agent`, `writeReport` in `src/evals/report.ts` | No code path reads it |

All files live directly under `.datactx/` except the `okf/` and `evals/` subdirectories.
Every writer creates the directory with `mkdir(..., { recursive: true })` and overwrites the file whole; nothing is merged with a previous version on disk.
Every reader goes through `readJson` in `src/adapters/cli/artifacts.ts`, which returns `null` both when the file is missing and when it is not valid JSON.
A malformed curation file is therefore silently treated as absent rather than reported.
Readers do not validate shapes beyond `JSON.parse`; the TypeScript types are a cast, not a check.

Timestamps named `generatedAt` are Unix epoch milliseconds (`Date.now()`).
One `inspect` run uses a single `now` value, so every `generatedAt` it writes is identical.

## `schema.json`

Per-table, per-column profiles.
Written by `writeArtifacts` as `{ generatedAt, tables: report.profiles }`, pretty-printed with two-space indentation.
The profiles come from `profileTable` in `src/engine/duckdb/profile.ts`, one DuckDB query set per column.

Top level:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `generatedAt` | number | required | Epoch milliseconds of the inspection |
| `tables` | `TableProfile[]` | required | One entry per loaded table, in load order; empty array when the source has no tables |

`TableProfile` (`src/core/types/index.ts`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `tableName` | string | required | Registered table or view name; for files, the sanitized file name without extension, de-duplicated with a `_2`, `_3` suffix |
| `rowCount` | number | required | `COUNT(*)` of the table |
| `columnCount` | number | required | Number of columns |
| `generatedAt` | number | required | Same value as the top-level `generatedAt` |
| `columns` | `ColumnProfile[]` | required | One entry per column, in `DESCRIBE` order |

`ColumnProfile`:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | required | Column name |
| `type` | string | required | DuckDB type string from `DESCRIBE` (for example `BIGINT`, `DOUBLE`, `VARCHAR`, `DATE`) |
| `kind` | `"numeric" \| "date" \| "text" \| "boolean" \| "other"` | required | Coarse class from `classifyType` in `src/core/sql/sql-utils.ts` |
| `nullCount` | number | required | `COUNT(*) - COUNT(column)`; `0` when the base query failed |
| `nullPercent` | number | required | `nullCount / rowCount * 100` as an unrounded float; `0` when the table is empty |
| `distinctCount` | number or `null` | required, nullable | `COUNT(DISTINCT column)`; `null` when the base query failed |
| `min` | number, string or `null` | required, nullable | Numeric kind: smallest value as a number; date kind: earliest value as a string (observed as `YYYY-MM-DD` for `DATE`); `null` for other kinds or when every value is null |
| `max` | number, string or `null` | required, nullable | Same rules as `min` |
| `avg` | number or `null` | required, nullable | Mean for numeric kind only; `null` otherwise |
| `topValues` | `{ value: string, count: number }[]` | required | Up to 5 most frequent non-null values, cast to text, ordered by count descending then value ascending; filled only for `text`, `boolean` and `other` kinds, `[]` for `numeric` and `date` |

All ten `ColumnProfile` keys are always present; the nullable ones hold `null` rather than being omitted.
Both sample datasets produced only `numeric`, `text` and `date` kinds and no `null` `distinctCount`.

Readers: `readArtifacts` returns `tables` as cached profiles.
`prepareDataset` (`src/adapters/dataset.ts`) feeds them to `buildSemanticModel` to derive dimensions and measures, and `runExplain` uses only the table names to report orphan tables.

## `relationships.json`

Inferred foreign-key style joins after `verdicts.json` has been applied.
Written by `writeArtifacts` as `{ generatedAt, relationships: report.relationships }`, pretty-printed.

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `generatedAt` | number | required | Epoch milliseconds of the inspection |
| `relationships` | `Relationship[]` | required | Curated edges; empty array when none |

`Relationship` (`src/core/types/discovery.ts`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `from` | `{ table: string, column: string }` | required | The foreign column |
| `to` | `{ table: string, column: string }` | required | The referenced unique key column |
| `confidence` | number | required | Integer 0 to 100, `Math.round` of a weighted blend of `signals` (`confidence` in `src/core/discovery/signals.ts`); discovery keeps only edges at or above 50 |
| `cardinality` | `"one-to-one" \| "many-to-one"` | required | Observed shape; `one-to-one` when the foreign side is also unique |
| `signals` | object | required | The four scoring inputs below, each 0 to 1 |
| `signals.valueOverlap` | number | required | Fraction of distinct foreign values found in the key; the decisive signal |
| `signals.nameSimilarity` | number | required | Name similarity between the foreign column and the key or referenced table |
| `signals.typeMatch` | number | required | 1 for identical types, lower for compatible types |
| `signals.cardinalityShape` | number | required | 1 for a clean many-to-one shape |

Inferred edges are sorted by confidence descending (`discoverRelationships` in `src/core/discovery/relationships.ts`).
After curation, overrides that replace an inferred edge keep its position and added overrides are appended at the end.
The 50 threshold here is the relationship constant `CONFIDENCE_FLOOR = 50` in `relationships.ts`, unrelated to the glossary floor of the same name.

Readers: `readArtifacts` in `prepareDataset` and in `runExplain`, each of which re-applies `verdicts.json` on top.

## `semantic-model.json`

The semantic model of named business entities, serialized as-is with `JSON.stringify(model, null, 2)`.
Written by `writeArtifacts` (`inspect`) from a model built after verdicts and without the glossary.
Rewritten by `writeSemanticModel` when `enrich --apply` applies at least one glossary change.

Top level (`SemanticModel`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `generatedAt` | number | required | Epoch milliseconds |
| `entities` | `SemanticEntity[]` | required | One entity per table, in table order |

`SemanticEntity`:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | required | PascalCase singular of the table name (`order_items` becomes `OrderItem`); collisions fall back to the full PascalCase table name, then a numeric suffix |
| `table` | string | required | Source table |
| `description` | string | optional | Absent after `inspect`; set only by a glossary merge |
| `synonyms` | string[] | required | Derived from the table name (table, singular, space-separated form, excluding the entity name); a glossary merge can append more |
| `dimensions` | `SemanticDimension[]` | required | Empty when no profiles were available |
| `measures` | `SemanticMeasure[]` | required | Empty when no profiles were available |
| `belongsTo` | string[] | required | Entity names this entity references |
| `hasMany` | string[] | required | Entity names referencing this one through a `many-to-one` edge |
| `hasOne` | string[] | required | Entity names referencing this one through a `one-to-one` edge; always written, empty in both samples |

`SemanticDimension`:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | required | The column name |
| `column` | string | required | The column name |
| `kind` | `"categorical" \| "time" \| "numeric" \| "boolean"` | required | The type allows four values; the current derivation emits only `categorical` and `time` |
| `grain` | `"day" \| "month" \| "year"` | optional | Present on `time` dimensions; the derivation always writes `day` |
| `values` | string[] | optional | Always on dimensions from boolean columns, and on dimensions from text columns with at most 25 distinct values and a non-empty `topValues`; holds the column's `topValues`, so at most 5 values, not the full value set |
| `description` | string | optional | Added by a glossary merge |
| `synonyms` | string[] | optional | Added by a glossary merge |

`SemanticMeasure`:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | required | `<table>_count` for the row count, `sum_<column>` for a numeric column; when two tables produce the same name, every holder is renamed `<table>_<name>` |
| `agg` | `"count" \| "sum"` | required | Aggregation |
| `column` | string | optional | Absent on `count`, present on `sum` |
| `grain` | string | optional in the type | The table the measure is counted once per; `inspect` writes it on every measure |
| `description` | string | optional | Added by a glossary merge |
| `synonyms` | string[] | optional | Added by a glossary merge |

Derivation rules (`buildSemanticModel` in `src/core/discovery/semantic-model.ts`): key columns (relationship endpoints and id-like names) produce neither dimensions nor measures.
Numeric columns always become `sum_` measures, never dimensions.
Date columns become `time` dimensions.
Text and `other` columns become `categorical` dimensions when they have at most 50 distinct values and at most half as many distinct values as rows.
Boolean columns become `categorical` dimensions with `values` set.

Readers: only `readSemanticModel`, used by `runExportOkf`.
`prepareDataset` never reads this file; `ask`, `mcp` and the eval harness always rebuild the model from tables, curated relationships and profiles.

## `semantic-model.yaml`

A hand-rolled YAML rendering of the same model by `renderSemanticYaml` in `src/core/discovery/semantic-model.ts`.
Written by `writeArtifacts` and rewritten by `writeSemanticModel`, always together with `semantic-model.json`.

Excerpt from the `fixtures/data` copy:

```yaml
# QueryPad semantic model
generated_at: 2026-12-14T16:55:46.605Z
entities:
  - name: Payment
    table: payments
    synonyms: [payments, payment]
    measures:
      - {name: payments_count, agg: count}
      - {name: sum_amount, agg: sum, column: amount}
    belongs_to:
      - User
```

| Key | Type | Required | Meaning |
| --- | --- | --- | --- |
| `generated_at` | ISO 8601 UTC string | required | `generatedAt` converted with `toISOString()` |
| `entities` | list | required | Rendered as the flow sequence `[]` when the model is empty |
| `entities[].name` | string | required | Entity name |
| `entities[].table` | string | required | Source table |
| `entities[].description` | string | optional | Emitted only when set |
| `entities[].synonyms` | flow list | optional | Emitted only when non-empty |
| `entities[].dimensions` | list of flow maps | optional | Emitted only when non-empty; each map has `name`, `column`, `kind`, then `grain`, `values` and `description` when set |
| `entities[].measures` | list of flow maps | optional | Emitted only when non-empty; each map has `name`, `agg` and `column` when set |
| `entities[].belongs_to` | list | optional | Emitted only when non-empty |
| `entities[].has_many` | list | optional | Emitted only when non-empty |
| `entities[].has_one` | list | optional | Emitted only when non-empty |

The YAML is a lossy view of the JSON.
It uses snake_case association keys where the JSON uses camelCase.
It omits measure `grain`, measure `description` and `synonyms`, and dimension `synonyms`, so glossary synonyms and measure descriptions appear only in `semantic-model.json`.
Scalars are double-quoted only when they are empty, carry leading or trailing whitespace, or contain one of `, : { } [ ] " #`; other scalars are written bare, so a generic YAML parser may read a value such as `true` or `2025` as a boolean or a number.
No code reads this file.

## `inspect-summary.md`

A Markdown overview for people and agents, built by `buildSummary` in `src/adapters/cli/artifacts.ts` and written by `writeArtifacts`.
It is not machine-parsed anywhere, so its layout is informative rather than a contract.

Sections, in order:

| Section | Content |
| --- | --- |
| `# QueryPad Inspection` | Title, then `Generated: <ISO timestamp>` |
| `## Tables (<n>)` | Per table a `### <table>` heading, a `Rows: <n> <sep> Columns: <n>` line where the separator is U+00B7 (middle dot), and a table with columns `Column`, `Type`, `Null`, `Distinct` |
| `## Relationships (<n>)` | A table with columns `Foreign`, `References`, `Confidence`, `Cardinality`, `Overlap`, or the line `No relationships inferred above the confidence threshold.` |
| `## Entities (<n>)` | One list item per entity, `- <Entity> (<table>)`, followed by the character U+2014 (em dash) and the `belongs_to`, `has_many` and `has_one` lists when any is non-empty; `No entities derived.` when empty |
| `## Skipped files (<n>)` | Present only when the folder held unsupported files |
| `## Next steps` | Three fixed bullets pointing at `verdicts.json` and the JSON artifacts |

Formatting details: `Null` is `nullPercent` with one decimal below 10 percent and none at or above; `Distinct` is `n/a` when `distinctCount` is `null`; row and distinct counts use `toLocaleString()`, so digit grouping depends on the host locale; `Overlap` is `valueOverlap` as a rounded percentage.
The entity lines contain U+2014, so any copy of this file into documentation that forbids that character has to be rewritten rather than pasted.

## `term-embeddings.json`

Documented from source, not from a generated file.
`inspect --embed` needs the optional `@huggingface/transformers` model `Xenova/all-MiniLM-L6-v2`, which was not present in the Transformers.js cache in this checkout, so running it would have downloaded the model.

Written by `runInspect` (`src/adapters/cli/inspect.ts`) through `writeTermEmbeddings` only when `inspect` is given `--embed`.
The entries are `buildTermCatalog(semanticModel)` (`src/core/discovery/term-catalog.ts`) over the model `inspect` just built, so they reflect curated relationships but no glossary.
Each entry's `text` is embedded by `createTransformersEmbedder` (`src/embed/transformers-embedder.ts`) with mean pooling and normalization.
The file is written compactly with `JSON.stringify(data)`, without indentation.

`TermEmbeddings` (`src/adapters/cli/artifacts.ts`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `model` | string | required | `EMBED_MODEL`, currently `Xenova/all-MiniLM-L6-v2` |
| `dim` | number | required | `EMBED_DIM`, currently `384` |
| `entries` | array | required | One entry per catalog term |
| `entries[].term` | string | required | Searchable surface string: an entity name, a synonym, a dimension name or a measure name |
| `entries[].kind` | `"entity" \| "synonym" \| "dimension" \| "measure"` | required | What the term is |
| `entries[].target` | object | required | What the term resolves to |
| `entries[].target.entity` | string | required | Entity name |
| `entries[].target.table` | string | required | Table name |
| `entries[].target.column` | string | optional | Set for dimensions and their synonyms |
| `entries[].target.metric` | string | optional | Measure name, set for measures and their synonyms |
| `entries[].text` | string | required | The string that was embedded (term plus a little context) |
| `entries[].vector` | number[] | required | The embedding, `dim` numbers long |

Reader: `readTermEmbeddings` in `runAsk` (`src/adapters/cli/ask.ts`).
When the file exists, `ask` gives the agent a hybrid `resolve_terms` that embeds the query and ranks the cached entries with both lexical and vector scores (`resolveTerms` in `src/core/discovery/term-search.ts`).
When it is absent, the toolkit falls back to lexical search over the catalog of the current model.
`model` and `dim` are recorded but never checked against the running embedder.
The MCP server never reads this file and always uses lexical resolution.

Consequences that follow from the code: a later `inspect` without `--embed` leaves an existing `term-embeddings.json` in place, so it can describe an older model.
While the file exists, `ask` resolves terms against its inspect-time catalog instead of the glossary-enriched model, so glossary synonyms are not searchable through `resolve_terms` in `ask` until the cache is removed.
No test covers `writeTermEmbeddings` or `readTermEmbeddings`.

## `verdicts.json`

User curation of the relationship graph: which inferred joins are wrong, and which joins should be edited or added.
No code path writes this file.
`VERDICTS_FILE` is referenced only by `readVerdicts`, and `writeArtifacts` leaves it untouched, which is why it survives re-inspection.
A person or an agent authors it by hand.

Example (the shape the README shows and `test/e2e-cli.test.ts` writes):

```json
{
  "verdicts": { "events.user_id->users.id": "rejected" },
  "overrides": []
}
```

`VerdictsDoc` (`src/core/discovery/verdicts.ts`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `verdicts` | object mapping relationship key to `"accepted" \| "rejected"` | required in the type, defaulted to `{}` when missing | Per-edge verdicts; only `"rejected"` has an effect, `"accepted"` is recorded and ignored |
| `overrides` | `Relationship[]` | required in the type, defaulted to `[]` when missing | Full relationship objects that replace or add edges |

The relationship key is `relationshipKey` in `src/core/discovery/relationships.ts`: `<from.table>.<from.column>-><to.table>.<to.column>`.
It is directional; the reversed key does not match.
An override must be a complete `Relationship` with `confidence`, `cardinality` and `signals`, because downstream code uses all of them: `buildSemanticModel` reads `cardinality`, `buildSummary` reads `signals.valueOverlap`, and `explain` reasons from the signals.

Readers: `readVerdicts` in `runInspect` before the model is built, in `prepareDataset` for `ask` and `mcp`, and in `runExplain`.
`enrich` and `export-okf` do not read it.

## `glossary.json`

The second curation layer: business meaning (descriptions and synonyms) mapped onto the schema.
Written by `runEnrich` (`src/adapters/cli/enrich.ts`) through `writeGlossary` on every `enrich` run, with or without `--apply`.
Each run overwrites the file with that run's extraction, so hand edits are lost on the next `enrich`.
A person or an agent can also author it directly; `prepareDataset` treats any file of this shape as curation.

`GlossaryDoc` (`src/adapters/cli/artifacts.ts`), pretty-printed:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `generatedAt` | number | required | Epoch milliseconds of the `enrich` run |
| `entries` | `GlossaryEntry[]` | required | Every extracted entry, including those that were not applicable; this is the only field any reader uses |
| `applied` | `AppliedChange[]` | required | Log of what `mergeGlossary` changed at `enrich` time; informational, never read |

`GlossaryEntry` (`src/core/discovery/glossary.ts`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `term` | string | required | The business term |
| `definition` | string | required | Becomes a `description`; an empty string sets nothing |
| `synonyms` | string[] | required | Added as synonyms on the target |
| `mapsTo` | `{ table: string, column?: string }` | optional | Target table, and column for a field-level term; an entry without it is never applied |
| `confidence` | number | required | 0 to 1; entries below the floor are not applied |
| `source` | string | optional | Provenance; carried but never used |

`AppliedChange`:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `target` | string | required | `<table>.<column>` for a column-level change, the entity name for an entity-level change |
| `field` | `"description" \| "synonyms"` | required | Which field changed |
| `value` | string | required | The description, or the added synonyms joined with `, ` |

When `enrich` builds entries from model output it runs them through `parseGlossary`, which defaults a missing `definition` to `""`, a missing `synonyms` to `[]` and a missing `confidence` to `0.5`.
`readGlossary` does not run `parseGlossary`, so a hand-written file gets no defaults.
A probe confirmed two consequences: an entry without `confidence` is applied, because `undefined < 0.5` is false, and an entry that resolves to a target but has no `synonyms` array makes `mergeGlossary` throw `synonyms is not iterable`, which fails `prepareDataset` and with it `ask` and `mcp`.
`readGlossary` expects the object shape; a bare array in `.datactx/glossary.json` has no `entries` key and is ignored.
The eval harness's `loadGlossary` (`src/evals/run-engine.ts`) accepts either the object shape or a bare array, and ignores extra keys such as the `note` in `evals/glossary-hard.json`.

Readers: `readGlossary` in `prepareDataset` for `ask` and `mcp`.
`inspect`, `explain` and `export-okf` do not read it.

## Re-application semantics

Curation files are inputs that every derivation re-applies; they are never baked in once and forgotten.

### Verdicts (`applyVerdicts`, `src/core/discovery/verdicts.ts`)

1. With no document (`null`), the input list is returned unchanged with a zero summary.
2. Every relationship whose key maps to `"rejected"` is removed.
3. Each override is then upserted by key into the remaining list: an existing edge with the same key is replaced in place and counted as `overridden`, a new key is appended and counted as `added`.
4. An override whose key is itself `"rejected"` is skipped, so a rejection wins over an override with the same key.
5. The summary `{ rejected, overridden, added }` counts only inferred edges for `rejected`; skipped overrides are not counted.
6. The function is pure and idempotent: applying the same document to an already-curated list returns the same list.

`runInspect` prints `Applied verdicts.json: <r> rejected, <o> overridden, <a> added.` when any count is non-zero.

Tests: `applyVerdicts is a no-op without a verdicts doc`, `applyVerdicts drops rejected edges`, `applyVerdicts upserts overrides by key`, `applyVerdicts: a rejected key also removes a matching override` and `applyVerdicts is idempotent on a curated list` in `test/verdicts.test.ts`; `e2e: verdicts.json curates inspect and explain` in `test/e2e-cli.test.ts` covers the CLI path and survival across re-inspection.

### Glossary (`mergeGlossary` and `CONFIDENCE_FLOOR`, `src/core/discovery/glossary.ts`)

1. The model is cloned first; the input model is never mutated.
2. An entry is skipped when `confidence < CONFIDENCE_FLOOR`, where `CONFIDENCE_FLOOR = 0.5`, so an entry at exactly 0.5 is applied.
3. An entry is skipped when it has no `mapsTo`, or when `mapsTo.table` matches no entity's `table`.
4. Without `mapsTo.column` the target is the entity.
5. With a column, the target is the dimension whose `column` matches, and failing that the measure whose `column` matches; this is how a term reaches a numeric column, which is always a `sum_` measure and never a dimension.
6. A column that is neither a dimension nor a measure (key columns, high-cardinality text, `count` measures, which have no column) drops the entry.
7. `definition` becomes `description` only when the target has none, so an existing description is never overwritten and the first matching entry wins.
8. Synonyms are trimmed and added unless blank, already present, or equal to the target's own name; the own name is the column name for a dimension or a measure (not the `sum_` measure name) and the entity name for an entity.

Measure and dimension synonyms are indexed by `buildTermCatalog`, which is the route from a business word such as "revenue" to an opaque column.

Tests in `test/glossary.test.ts`: `mergeGlossary applies descriptions + synonyms and grounds on the schema` (unknown table, unknown column and confidence 0.2 are dropped), `mergeGlossary does not overwrite an existing description`, `mergeGlossary annotates a measure, so money terms are no longer dropped`, `mergeGlossary adds dimension synonyms and skips its own column name`, `a business word resolves to an opaque measure only once the glossary is applied` and `prepareDataset applies glossary.json as curation, like verdicts.json`.
No test pins the exact 0.5 boundary; a probe confirmed that 0.5 is applied.

### Order of application

`runInspect` (`src/adapters/cli/inspect.ts`): profile every table, `discoverRelationships`, `applyVerdicts` with `verdicts.json`, `buildSemanticModel` from the curated relationships, then `writeArtifacts`.
It does not apply the glossary, so the semantic model files it writes carry no glossary content.

`prepareDataset` (`src/adapters/dataset.ts`), shared by `ask`, `mcp` and the eval harness:

1. Load the source's tables live (`source.load`).
2. Read cached `relationships.json` and `schema.json` (`readArtifacts`).
3. If cached relationships exist, use them and skip discovery; otherwise profile (reusing cached profiles when `schema.json` alone exists) and run `discoverRelationships`.
4. Apply `verdicts.json` with `applyVerdicts`; this is idempotent on a cache that `inspect` already curated.
5. Build the semantic model with `buildSemanticModel` from the live table names, the curated relationships and the profiles; when relationships came from cache but `schema.json` did not exist, profiles are undefined and entities get no dimensions or measures.
6. Apply the glossary with `mergeGlossary`: entries from `options.glossary` when given, otherwise from `.datactx/glossary.json`, otherwise none.
7. Build the grounding context with `buildAskContext`.

So verdicts always act before model derivation and the glossary always after it, in every surface.
`enrich` is the exception: `runEnrich` profiles afresh, runs discovery, builds the model and merges the glossary without reading `verdicts.json` or any cached artifact.
The model that `enrich --apply` writes to `semantic-model.yaml` and `.json` can therefore contain associations from rejected joins, and the next `inspect` overwrites both files with a model that has no glossary content, while `glossary.json` survives.

### Cached-artifact reuse

`prepareDataset` prefers `relationships.json` and `schema.json` over recomputation and never reads `semantic-model.json`.
Because the cached relationships were already curated when `inspect` wrote them, re-applying verdicts is safe, and a new rejection or override added after `inspect` takes effect immediately in `ask` and `mcp`.
Removing a rejection does not bring the edge back until the next `inspect`, because the cached list no longer contains it.
Tables always come from the live source while relationships and profiles can come from cache, so a cache that predates a data change is used as-is until `inspect` runs again.
No test exercises the cached path of `prepareDataset` directly.

### The glossary option override and the eval harness

`loadEvalDataset` in `src/evals/run-engine.ts` calls `prepareDataset` with `outDir` set to `/dev/null`, so the suites read no `schema.json`, `relationships.json`, `verdicts.json` or `glossary.json` and grade what the engine derives now.
Curation is passed explicitly instead: `eval engine` and `eval agent` take `--glossary <path>`, which is loaded by `loadGlossary` and passed as `options.glossary`.
`options.glossary` replaces `.datactx/glossary.json` entirely rather than merging with it, and even an empty array suppresses the file.
`npm run eval:engine:hard` uses this with `--glossary evals/glossary-hard.json`.
The comment on `glossaryFile` in `run-engine.ts` names `evals/dataset-hard/glossary.json`, which does not exist; the committed file is `evals/glossary-hard.json`.
The test `prepareDataset applies glossary.json as curation, like verdicts.json` covers both the `/dev/null` behaviour and the explicit override.

## Other outputs under `.datactx/`

`okf/`: `export-okf` reads `semantic-model.json` with `readSemanticModel`, builds an Open Knowledge Format bundle with `buildOkfBundle` (`src/core/discovery/okf-export.ts`) and writes it with `writeOkfBundle`.
The bundle is an `index.md` plus one `<table>.md` per entity, each Markdown with YAML frontmatter.
It reflects glossary content only if the last write of `semantic-model.json` came from `enrich --apply`.
`export-okf` exits 1 with guidance when `semantic-model.json` is missing.
Tests: `runExportOkf writes the bundle from the persisted model` in `test/okf-export.test.ts` and `e2e: export-okf emits an interlinked OKF bundle` in `test/e2e-cli.test.ts`.

`evals/`: `writeReport` in `src/evals/report.ts` writes one `SuiteReport` JSON per run to `.datactx/evals/` resolved against the current directory, not the dataset folder.
File names are `<suite>[-<arm>][-<dataset folder name>]-<generatedAt>.json`.
`--json` prints the report instead of writing it.
An A/B run writes one report per arm.
The `SuiteReport` shape is defined in `src/evals/types.ts` and is outside the scope of this document.
