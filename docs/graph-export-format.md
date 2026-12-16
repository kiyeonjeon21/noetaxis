# The portable graph format

This document specifies the portable form of a Data Context Graph: one JSON document that holds everything a graph file holds, so a graph can leave its SQLite file and come back without loss.
`noetaxis graph export --graph <FILE>` writes it on stdout, and `noetaxis graph import <FILE> --graph <FILE>` reads it into an empty graph file.
The code is `crates/noetaxis-core/src/graph/portable.rs` (the document, `to_json`, `parse` and `check`) and `GraphStore::export_portable` and `GraphStore::import_portable` in `crates/noetaxis-core/src/graph/store.rs`.
[ADR 0015](decisions/0015-datactx-import-and-portable-graph-export.md) records why the format is a versioned JSON document and not a copy of the SQLite file.

## Versions

| Field | Value | Code constant |
| --- | --- | --- |
| `format` | `"noetaxis-graph"` | `graph::portable::PORTABLE_FORMAT` |
| `formatVersion` | `1` | `graph::portable::PORTABLE_FORMAT_VERSION` |
| `graphSchemaVersion` | `3` | `graph::GRAPH_SCHEMA_VERSION` in `crates/noetaxis-core/src/graph/model.rs` |

`formatVersion` is the version of this document's shape.
A change to the shape, such as a new section or field, is a new format version.

`graphSchemaVersion` is the schema version of the graph file the document was exported from, which is also the only version a build imports into.
Version 3 is the schema whose decisions may have no confidence, cardinality and signals (all three together); see the module documentation of `crates/noetaxis-core/src/graph.rs`, "Storage".
A graph file of an older schema version is migrated when it is opened, so its export always carries the build's version.

## The document

The document is one JSON object with seven keys, always in this order:

| Key | Type | Meaning |
| --- | --- | --- |
| `format` | string | The format name, `"noetaxis-graph"`. |
| `formatVersion` | integer | The format version, `1`. |
| `graphSchemaVersion` | integer | The graph schema version, `3`. |
| `source` | string or `null` | The source the graph is bound to, such as `shop.db` or the folder name given to `import-datactx`; `null` for a graph without any revision. |
| `revisions` | array of revision objects | Every revision, numbered from 1, in order. |
| `decisions` | array of decision objects | The whole decision history, in the order the decisions were recorded. |
| `items` | array of item objects | The items kept outside the revisions: ingested items and glossary terms, in stored order. |

Every time is an integer of milliseconds since the Unix epoch, from 0 up to the largest signed 64-bit integer.
Every node identifier is written as `<kind>:<name>`, such as `column:"shop.db"."main"."Orders"."customer_id"`, as the module documentation of `crates/noetaxis-core/src/graph.rs` defines it.

### A revision

One recording run, or the revision of one `.datactx` import, with everything it recorded.

| Key | Type | Meaning |
| --- | --- | --- |
| `number` | integer | The revision number; the first revision is 1 and each next one is one more. |
| `observedAt` | integer | When the run observed the source. |
| `nodes` | array of node objects | The nodes of the revision, in the order the run recorded them. |
| `edges` | array of edge objects | The edges of the revision, in the order the run recorded them. |
| `conflicts` | array of conflict objects | The conflicts this revision recorded for decided relationships, in the order recorded. |

### A node

| Key | Type | Meaning |
| --- | --- | --- |
| `id` | string | The node identifier. |
| `kind` | string | `source`, `table`, `column`, `relationship`, `entity`, `dimension`, `measure`, `glossary-term` or `observation`; always the kind the identifier starts with. |
| `status` | string | `declared`, `observed`, `inferred` or `generated`; never `approved`. |
| `confidence` | number or `null` | From 0 to 100 for a relationship, from 0 to 1 for a glossary term, `null` where there is none. |
| `properties` | JSON value | The facts of the node, exactly as stored: an object whose keys depend on the kind. |

The properties are the ones a recording run or an import writes, kept verbatim.
A relationship has `key`, `from`, `to`, `cardinality`, `signals`, `kind`, `provenance` and `observedAt`; a table or a column has its `profile`; a glossary term has `term`, `definition`, `synonyms`, `mapsTo`, `provenance` and `recordedAt`.

### An edge

| Key | Type | Meaning |
| --- | --- | --- |
| `id` | string | `<kind>(<from>, <to>)`, always the identifier of its kind and nodes. |
| `kind` | string | `contains`, `has-column`, `from-column`, `to-column`, `describes-table`, `has-dimension`, `has-measure`, `belongs-to`, `has-many`, `has-one`, `maps-to` or `about`. |
| `from` | string | The identifier of the node the edge starts at. |
| `to` | string | The identifier of the node the edge ends at. |
| `status` | string | As for a node; never `approved`. |
| `confidence` | number or `null` | The confidence, where there is one. |
| `properties` | JSON value | The facts of the edge, exactly as stored. |

### A conflict

A conflict belongs to the revision whose `conflicts` array holds it.

| Key | Type | Meaning |
| --- | --- | --- |
| `relationship` | string | The identifier of the decided relationship node; always a `relationship:` identifier. |
| `key` | string | Its `relationshipKey`, `from_table.from_column->to_table.to_column`. |
| `reason` | string | `endpoint-missing` or `overlap-below-floor`. |
| `overlap` | number or `null` | The value overlap the run measured for `overlap-below-floor`; `null` for `endpoint-missing`. |

### A decision

One entry of the append-only decision history, with the relationship node as it was when decided.
Every decision has status `approved`; the status is implied and not written.

| Key | Type | Meaning |
| --- | --- | --- |
| `key` | string | The `relationshipKey` the decision was recorded for. |
| `relationship` | string | The identifier of the relationship node; always a `relationship:` identifier. |
| `verdict` | string | `accepted` or `rejected`. |
| `recordedBy` | string | Who or what recorded it, such as `cli` for `graph accept` and `graph reject`, or `import:verdicts.json` for a verdict of an imported `.datactx` folder. |
| `decidedAt` | integer | When it was recorded. |
| `facts` | object or `null` | The relationship's facts when decided, or `null` for a relationship known only by its key. |
| `node` | object | The relationship node as decided: `status` (never `approved`), `confidence` (number or `null`) and `properties` (JSON value), with the meanings of a node. |

`facts`, when present, has three keys:

| Key | Type | Meaning |
| --- | --- | --- |
| `confidence` | integer | From 0 to 100. |
| `cardinality` | string | `many-to-one` or `one-to-one`. |
| `signals` | object | The numbers `valueOverlap`, `nameSimilarity`, `typeMatch` and `cardinalityShape`, in this order. |

### An item

An item is a node or an edge kept outside the revisions, one current copy per identifier, such as an ingested observation or a glossary term.
It is a node object or an edge object with one more key, `element`, written first: `"node"` or `"edge"`.

## Provenance

The `importedFrom` of an imported `.datactx` folder, `{"file": <name>, "generatedAt": <integer or null>}`, is a property, so it appears in the `properties` of every imported node and edge of a revision, of every imported glossary term among the `items`, and of the `node` of a decision on a relationship known only by its key.
A decision's own provenance is its `recordedBy`.
A glossary term's `provenance.source` keeps the glossary entry's `source`, such as `finance-glossary.md`.

## Ordering and determinism

Every object is written from a struct whose keys are in the order of the tables above, and the objects inside a `properties` value are written with their keys in sorted order.
Revisions are in number order, nodes, edges and conflicts in the order their revision recorded them, decisions in the order recorded and items in stored order.
The document is pretty-printed with two-space indentation; `noetaxis graph export` adds one trailing newline.
The same graph therefore gives the same bytes, and an export, an import into an empty graph file and a second export give byte-equal documents.

Numbers are written in their shortest exact form and read back exactly: the workspace enables the `float_roundtrip` feature of `serde_json`, without which a number such as `0.30000000000000004` could be read back one unit in the last place off and the second export would differ.

## Importing

`noetaxis graph import` validates the whole document before the graph file is opened or created, and `GraphStore::import_portable` checks it again before anything is written.

The target graph must be empty: no bound source, revision, decision or item.
A portable graph is never merged into another one; an import into a graph that holds anything is refused, naming what it holds, and the graph stays unchanged.

The import is one transaction: it binds the source, writes every revision with its number, time, nodes, edges and conflicts as recorded, appends every decision in order through the store's single function that writes status `approved`, with its verdict, recorded-by, time, facts and node as decided, stores every item in order, and commits.
Any failure, including one after earlier revisions are written, leaves the graph empty.

## Refusals

A document is refused with an error naming its JSON path, such as `$.revisions[0].nodes[3].status`, for:

- invalid JSON, at `$`;
- a wrong shape: a value of the wrong type, a missing key or a key this format version does not define;
- a `format` other than `"noetaxis-graph"`, a `formatVersion` other than `1` or a `graphSchemaVersion` other than `3`, each naming the value found and the one supported, checked before anything else is read;
- an unknown node kind, edge kind, status, verdict, cardinality or conflict reason;
- status `approved` on a node, an edge, an item or the node of a decision, since only the decision history holds approved knowledge;
- a node whose `kind` is not its identifier's, or an edge whose `id` is not the one of its kind and nodes;
- revision numbers that are not 1, 2, 3 and so on, in order, and revisions without a `source`;
- a conflict or a decision whose `relationship` is not a relationship node, and a decision in a document without revisions;
- a decision confidence above 100;
- two items with the same identifier.

## What is not exported

The document holds the graph's content, not the SQLite file: the physical layout (tables, indexes, triggers, row identifiers, decision sequence numbers, the WAL and the page layout) is not part of it.
The import rebuilds that layout from the schema of the build it runs on, and the decision history keeps its order, so the sequence numbers come out the same.
