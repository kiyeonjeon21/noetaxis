# The tools of noetaxis mcp

`noetaxis mcp` declares twelve tools, in this order: `list_sources`, `describe_schema`, `describe_table`, `list_relationships`, `get_semantic_model`, `resolve_term`, `list_metrics`, `validate_sql`, `get_verified_knowledge`, `execute_query`, `inspect_artifact` and `propose_semantic_correction`.
The first nine are discovery tools: they only read, run no query and record nothing.
`execute_query` runs one read-only SQL statement as an agent query of the bound session, which the daemon records in the workspace; `inspect_artifact` reads the rows of its result by pages and records nothing.
`propose_semantic_correction` proposes a verdict on a relationship, which the daemon records as a pending approval, and waits for a person's decision; no tool lists, shows, approves or denies an approval.
A server bound to an Agent block with `--agent-block` declares a thirteenth tool last, `permission_prompt`, the tool Claude Code asks before it uses a tool; a server bound to none does not declare it and answers a call of it as of an unknown tool.
Every tool but `execute_query`, `propose_semantic_correction` and `permission_prompt` is declared read-only in its annotations; every tool is declared non-destructive, idempotent and closed-world, those three because a repeated call with the same idempotency key records nothing more.
[README.md](README.md) describes how to launch the server, the result and its caps, the query policy and the error shape.

## Rules every tool follows

Each tool's input schema is a JSON Schema object that names its properties and allows no other (`additionalProperties: false`), but that of `permission_prompt`, whose input is what Claude Code passes to a permission prompt tool and may hold more.
Arguments that do not fit it are the tool error `invalid_arguments`.
Every tool but `list_sources` takes a `source_id`, the ID of a source of the bound workspace as `list_sources` gives it.
It first lists the bound workspace's sources and refuses any other ID with `unknown_source`, with the same message whether no source has the ID or a source of another workspace has it.
The tools that read a source's graph answer its latest recorded discovery, and refuse a source that was never discovered with `source_not_discovered`; `validate_sql` needs no discovery.

Every successful result is one JSON object with its fields, one array of items and the boolean `truncated`; the result of `propose_semantic_correction` answers one outcome and has no array of items, and the answer of `permission_prompt` is the one Claude Code reads from a permission prompt tool, without `truncated`.
Two caps bound it, the same for every tool: at most 200 items by default (`--max-items`, from 1 to 200) and at most 65536 bytes of compact JSON text by default (`--max-bytes`, from 256 to 65536).
The server keeps the longest prefix of the items that fits both caps, and `truncated` is true exactly when it dropped one.
The items of the two query tools are rows, so a row is kept or dropped whole, and the items cap is also their rows cap; their pages hold at most 50 rows unless `inspect_artifact` is given another `limit`.

## The examples

The examples call a server bound to the workspace `ws_01jfz8m7r1n5c2h3k4p5q6r7s8` and its session `ses_01jfz8n2a7b8c9d0e1f2g3h4j5`, which hold two discovered sources:

- `shop`, ID `src_01jfz8v7c8d9e0f1g2h3j4k5m6`, a SQLite database with the tables `Customers`, `OrderItems`, `Orders`, `Products` and `Shipments`, three declared foreign keys and one inferred relationship;
- `activity`, ID `src_01jfz8v2b3c4d5e6f7g8h9j0k1`, a directory of CSV files `events`, `payments` and `users`.

They are the committed fixtures `crates/noetaxis-core/tests/fixtures/sample.db` and `fixtures/data`, and the test of these documents runs every example call against them.
Each example call is the `params` of a `tools/call` request; an example result is the structured content of the answer, also its text content as compact JSON.
An example says when the server was started with a lowered cap.
The artifact `art_01jfz8m7r1n5c2h3k4p5q6r7sd` of the `inspect_artifact` example is the one the `execute_query` example created.
The examples of `permission_prompt` call a server bound to the Agent block `blk_01jfz94a5b6c7d8e9f0g1h2j3k` of that session, which runs a turn, in a workspace whose Claude Code allow list names `Read`.

## `list_sources`

Lists the data sources of the bound workspace: each source's ID, name, kind and location, without any password.
Every other tool takes one of these IDs as `source_id`.

<!-- schema: list_sources -->
```json
{
  "type": "object",
  "properties": {},
  "additionalProperties": false
}
```

Caps: the items are `sources`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `workspace_id` | string | The bound workspace. |
| `session_id` | string | The bound session. |
| `sources` | array | The workspace's sources, in the order they were registered: `id`, `name`, `kind` (`sqlite`, `duckdb`, `csv`, `parquet`, `json` or `postgres`) and `location`, a path or a PostgreSQL URL without a password. |
| `truncated` | boolean | Whether a source was dropped by a cap. |

<!-- example-call: list_sources -->
```json
{"name": "list_sources", "arguments": {}}
```

<!-- example-result: list_sources -->
```json
{
  "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
  "session_id": "ses_01jfz8n2a7b8c9d0e1f2g3h4j5",
  "sources": [
    {"id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6", "name": "shop", "kind": "sqlite", "location": "/srv/data/shop.db"},
    {"id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1", "name": "activity", "kind": "csv", "location": "/srv/data/activity"}
  ],
  "truncated": false
}
```

## `describe_schema`

Lists the tables of a source's latest recorded discovery, each with its schema, name, row count and column names.
A source that was never discovered is refused with `source_not_discovered`.

<!-- schema: describe_schema -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    }
  },
  "required": ["source_id"],
  "additionalProperties": false
}
```

Caps: the items are `tables`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `tables` | array | The tables: `schema`, `name`, `row_count` (an integer, or null when discovery did not count) and `columns`, the column names in their order. |
| `truncated` | boolean | Whether a table was dropped by a cap. |

<!-- example-call: describe_schema -->
```json
{"name": "describe_schema", "arguments": {"source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6"}}
```

With `--max-items 2`, the first two of the five tables:

<!-- example-result: describe_schema -->
```json
{
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "revision": 1,
  "tables": [
    {
      "schema": "main",
      "name": "Customers",
      "row_count": 4,
      "columns": ["Customer ID", "email", "Display Name", "is_active", "created_at", "notes"]
    },
    {
      "schema": "main",
      "name": "OrderItems",
      "row_count": 6,
      "columns": ["order_id", "line_no", "sku", "quantity", "unit_price"]
    }
  ],
  "truncated": true
}
```

## `describe_table`

Describes one table of a source's latest recorded discovery: each column's name, declared type, nullability, position and the foreign keys the source declares on it.
The table name is matched exactly, else without regard to ASCII case when that names one table.
A name it does not find is `unknown_table`, and a name that tables of several schemas have, without `schema`, is `ambiguous_table`.

<!-- schema: describe_table -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "table": {
      "type": "string",
      "description": "The table's name."
    },
    "schema": {
      "type": "string",
      "description": "The table's schema, needed only when tables of several schemas have the name."
    }
  },
  "required": ["source_id", "table"],
  "additionalProperties": false
}
```

Caps: the items are `columns`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `schema` | string | The table's schema. |
| `table` | string | The table's name as the source spells it. |
| `row_count` | integer or null | The table's row count when discovery counted it. |
| `columns` | array | The columns in their order: `name`, `declared_type` (or null), `nullable` (or null when unknown), `ordinal` (from 0, or null) and `constraints`, the foreign keys declared on the column, each with `type` `foreign_key`, its `name` or null and `references`, the `schema`, `table` and `column` it references. |
| `truncated` | boolean | Whether a column was dropped by a cap. |

<!-- example-call: describe_table -->
```json
{"name": "describe_table", "arguments": {"source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6", "table": "Orders"}}
```

<!-- example-result: describe_table -->
```json
{
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "revision": 1,
  "schema": "main",
  "table": "Orders",
  "row_count": 4,
  "columns": [
    {"name": "id", "declared_type": "INTEGER", "nullable": false, "ordinal": 0, "constraints": []},
    {
      "name": "Customer ID",
      "declared_type": "INTEGER",
      "nullable": false,
      "ordinal": 1,
      "constraints": [
        {
          "type": "foreign_key",
          "name": null,
          "references": {"schema": "main", "table": "Customers", "column": "Customer ID"}
        }
      ]
    },
    {"name": "region", "declared_type": "TEXT", "nullable": false, "ordinal": 2, "constraints": []},
    {"name": "order_number", "declared_type": "INTEGER", "nullable": false, "ordinal": 3, "constraints": []},
    {"name": "placed_at", "declared_type": "TIMESTAMP", "nullable": false, "ordinal": 4, "constraints": []},
    {"name": "total", "declared_type": "DECIMAL(10,2)", "nullable": true, "ordinal": 5, "constraints": []}
  ],
  "truncated": false
}
```

## `list_relationships`

Lists the relationships of a source's latest recorded discovery: each one's key, its two columns, how it was found and its status with its confidence.
With `table`, only the relationships with that table at either end, matched exactly.
A source that was never discovered is refused with `source_not_discovered`.

<!-- schema: list_relationships -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "table": {
      "type": "string",
      "description": "Only the relationships with this table at either end."
    }
  },
  "required": ["source_id"],
  "additionalProperties": false
}
```

Caps: the items are `relationships`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `relationships` | array | The relationships: `key`, `<TABLE>.<COLUMN>-><TABLE>.<COLUMN>`; `from` and `to`, each a `schema`, `table` and `column`; `kind`, `declared` by the source or `inferred` by discovery; `status`, `declared`, `inferred` or `approved` after a user's decision; and `confidence`, from 0 to 100, absent when there is none. |
| `truncated` | boolean | Whether a relationship was dropped by a cap. |

<!-- example-call: list_relationships -->
```json
{"name": "list_relationships", "arguments": {"source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6", "table": "Orders"}}
```

<!-- example-result: list_relationships -->
```json
{
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "revision": 1,
  "relationships": [
    {
      "key": "OrderItems.order_id->Orders.id",
      "from": {"schema": "main", "table": "OrderItems", "column": "order_id"},
      "to": {"schema": "main", "table": "Orders", "column": "id"},
      "kind": "declared",
      "status": "declared",
      "confidence": 100
    },
    {
      "key": "Orders.Customer ID->Customers.Customer ID",
      "from": {"schema": "main", "table": "Orders", "column": "Customer ID"},
      "to": {"schema": "main", "table": "Customers", "column": "Customer ID"},
      "kind": "declared",
      "status": "declared",
      "confidence": 100
    },
    {
      "key": "Shipments.order_id->Orders.id",
      "from": {"schema": "main", "table": "Shipments", "column": "order_id"},
      "to": {"schema": "main", "table": "Orders", "column": "id"},
      "kind": "inferred",
      "status": "inferred",
      "confidence": 100
    }
  ],
  "truncated": false
}
```

## `get_semantic_model`

The semantic model of a source's latest recorded discovery: one entity per table, with its dimensions, its measures and the entities it belongs to, has many of and has one of.
A measure is the definition of a metric; `list_metrics` lists them across entities.
A source that was never discovered is refused with `source_not_discovered`.

<!-- schema: get_semantic_model -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    }
  },
  "required": ["source_id"],
  "additionalProperties": false
}
```

Caps: the items are `entities`, at most 200 and 65536 bytes by default; it returns no rows.
An entity is one item with all its dimensions and measures, so the bytes cap drops whole entities.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `entities` | array | The entities in model order: `name`, `table`, `description` (or null), `synonyms`, `dimensions`, `measures`, `belongs_to`, `has_many` and `has_one`, the last three the names of other entities. A dimension has `name`, `column`, `kind` (`categorical` or `time`), `grain` of a time dimension, `day` (or null), `values` of a categorical one (or null), `description` and `synonyms`. A measure has `name`, `agg`, `column` (null for a count), `grain`, `description` and `synonyms`. |
| `truncated` | boolean | Whether an entity was dropped by a cap. |

<!-- example-call: get_semantic_model -->
```json
{"name": "get_semantic_model", "arguments": {"source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1"}}
```

With `--max-items 1`, the first of the three entities:

<!-- example-result: get_semantic_model -->
```json
{
  "source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1",
  "revision": 1,
  "entities": [
    {
      "name": "Event",
      "table": "events",
      "description": null,
      "synonyms": ["events", "event"],
      "dimensions": [
        {
          "name": "event_type",
          "column": "event_type",
          "kind": "categorical",
          "grain": null,
          "values": ["login", "view", "purchase", "logout"],
          "description": null,
          "synonyms": []
        }
      ],
      "measures": [
        {"name": "events_count", "agg": "count", "column": null, "grain": "events", "description": null, "synonyms": []}
      ],
      "belongs_to": ["User"],
      "has_many": [],
      "has_one": []
    }
  ],
  "truncated": true
}
```

## `resolve_term`

Finds the entities, dimensions and measures of a source's semantic model that a business term names, best first, by lexical matching only: the words of each name and synonym against the words of `term`.
The daemon answers 5 matches when `limit` is absent and at most 50; a term that matches nothing answers no match.
A source that was never discovered is refused with `source_not_discovered`, and an empty term with `invalid_request`.

<!-- schema: resolve_term -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "term": {
      "type": "string",
      "description": "The words to resolve."
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 50,
      "description": "The most matches to answer, 5 when absent."
    }
  },
  "required": ["source_id", "term"],
  "additionalProperties": false
}
```

Caps: the items are `matches`, at most 200 and 65536 bytes by default, which `limit` keeps at 50 or fewer; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `matches` | array | The matches, best first: `term`, the name or synonym that matched; `kind`, `entity`, `dimension`, `measure` or `synonym`; `target`, the `entity` and `table` it names, with the `column` of a dimension and the `metric` of a measure (each null otherwise); and `score`, higher for a better match. |
| `truncated` | boolean | Whether a match was dropped by a cap. |

<!-- example-call: resolve_term -->
```json
{"name": "resolve_term", "arguments": {"source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1", "term": "revenue by plan", "limit": 3}}
```

<!-- example-result: resolve_term -->
```json
{
  "source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1",
  "revision": 1,
  "matches": [
    {
      "term": "plan",
      "kind": "dimension",
      "target": {"entity": "User", "table": "users", "column": "plan", "metric": null},
      "score": 0.01639344262295082
    }
  ],
  "truncated": false
}
```

## `list_metrics`

Lists the metric definitions of a source's semantic model: each measure with its entity, table, aggregation, column and grain.
With `entity`, only the measures of the entity with that name or table; an `entity` that names no entity answers no metric.
A source that was never discovered is refused with `source_not_discovered`.

<!-- schema: list_metrics -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "entity": {
      "type": "string",
      "description": "Only the measures of the entity with this name or table."
    }
  },
  "required": ["source_id"],
  "additionalProperties": false
}
```

Caps: the items are `metrics`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `metrics` | array | The measures in model order: `name`, `entity`, `table`, `agg` (such as `count` or `sum`), `column` (null for a count of rows), `grain`, `description` (or null) and `synonyms`. |
| `truncated` | boolean | Whether a metric was dropped by a cap. |

<!-- example-call: list_metrics -->
```json
{"name": "list_metrics", "arguments": {"source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1", "entity": "Payment"}}
```

<!-- example-result: list_metrics -->
```json
{
  "source_id": "src_01jfz8v2b3c4d5e6f7g8h9j0k1",
  "revision": 1,
  "metrics": [
    {
      "name": "payments_count",
      "entity": "Payment",
      "table": "payments",
      "agg": "count",
      "column": null,
      "grain": "payments",
      "description": null,
      "synonyms": []
    },
    {
      "name": "sum_amount",
      "entity": "Payment",
      "table": "payments",
      "agg": "sum",
      "column": "amount",
      "grain": "payments",
      "description": null,
      "synonyms": []
    }
  ],
  "truncated": false
}
```

## `validate_sql`

Checks statements against a source without running any.
For each statement the daemon answers the engine and the sources it would run on with the reason, and whether the source's connector accepts it as one read-only statement.
A write, such as an `INSERT`, `UPDATE`, `DELETE` or `DROP`, or several statements in one, is answered with `read_only: false` and the refusal code `read_only`; a statement the connector cannot parse is `read_only: false` with `query_failed`.
Nothing is executed and nothing changes: no event, block, query or artifact is recorded, and the source is opened read-only.
A refused statement is an answer, not a tool error; a source the daemon cannot open is the tool error `source_unavailable`, and an empty statement is `invalid_request`.
Validation needs no discovery.

<!-- schema: validate_sql -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "statements": {
      "type": "array",
      "items": {"type": "string"},
      "minItems": 1,
      "description": "The statements to check, each one SQL statement."
    }
  },
  "required": ["source_id", "statements"],
  "additionalProperties": false
}
```

Caps: the items are `results`, at most 200 and 65536 bytes by default; it returns no rows.
Only the statements within the items cap are checked, and the result is `truncated` when there were more.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `results` | array | One result per statement, in the order given: `index`, from 0; `route`, the `engine` (such as `sqlite`, `duckdb` or `postgres`), the `sources` by name and the `reason`; `read_only`, whether the connector accepts the statement; and `refusal`, null or the `code` and `message` an execution of it would fail with. |
| `truncated` | boolean | Whether a statement was left unchecked or a result dropped by a cap. |

<!-- example-call: validate_sql -->
```json
{
  "name": "validate_sql",
  "arguments": {
    "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
    "statements": ["SELECT region, sum(total) FROM Orders GROUP BY region", "DELETE FROM Orders"]
  }
}
```

<!-- example-result: validate_sql -->
```json
{
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "results": [
    {
      "index": 0,
      "route": {
        "engine": "sqlite",
        "sources": ["shop"],
        "reason": "`shop` is a SQLite database, which SQLite executes natively"
      },
      "read_only": true,
      "refusal": null
    },
    {
      "index": 1,
      "route": {
        "engine": "sqlite",
        "sources": ["shop"],
        "reason": "`shop` is a SQLite database, which SQLite executes natively"
      },
      "read_only": false,
      "refusal": {
        "code": "read_only",
        "message": "read-only source: only a statement that reads data and returns rows can run"
      }
    }
  ],
  "truncated": false
}
```

## `get_verified_knowledge`

The verified knowledge of a source's graph: only the items the source declares and those a user decided on, each labeled with its status, `declared` or `approved`.
An approved item carries its latest decision, `accepted` or `rejected`, who recorded it and when, so a rejected relationship is known not to hold.
Nothing `inferred`, `observed` or `generated` is in it.
Status `approved` comes only from a decision on the graph, through `noetaxis graph accept` or `noetaxis graph reject`, an import of decisions, or a person's approval of a correction `propose_semantic_correction` proposed, which the daemon records with the person as the decider; no tool writes it.
A source that was never discovered is refused with `source_not_discovered`.

<!-- schema: get_verified_knowledge -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    }
  },
  "required": ["source_id"],
  "additionalProperties": false
}
```

Caps: the items are `items`, at most 200 and 65536 bytes by default; it returns no rows.

| Field | Type | Meaning |
| --- | --- | --- |
| `source_id` | string | The source. |
| `revision` | integer | The revision of the source's graph that was read. |
| `items` | array | The items in graph order: `id`, the item's key in the graph; `kind`, such as `source`, `table`, `column` or `relationship`; `label`, a short name; `status`, `declared` or `approved`; `confidence`, from 0 to 100, or null; and `decision`, `decided_by` and `decided_at` (milliseconds since the Unix epoch) of an approved item, null for a declared one. |
| `truncated` | boolean | Whether an item was dropped by a cap. |

<!-- example-call: get_verified_knowledge -->
```json
{"name": "get_verified_knowledge", "arguments": {"source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6"}}
```

With `--max-items 3`, after `noetaxis graph accept 'OrderItems.sku->Products.sku'` on the source's graph:

<!-- example-result: get_verified_knowledge -->
```json
{
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "revision": 1,
  "items": [
    {
      "id": "source:\"shop\"",
      "kind": "source",
      "label": "shop",
      "status": "declared",
      "confidence": null,
      "decision": null,
      "decided_by": null,
      "decided_at": null
    },
    {
      "id": "relationship:\"shop\".\"main\".\"OrderItems\".\"order_id\"->\"shop\".\"main\".\"Orders\".\"id\"",
      "kind": "relationship",
      "label": "OrderItems.order_id->Orders.id",
      "status": "declared",
      "confidence": 100,
      "decision": null,
      "decided_by": null,
      "decided_at": null
    },
    {
      "id": "relationship:\"shop\".\"main\".\"OrderItems\".\"sku\"->\"shop\".\"main\".\"Products\".\"sku\"",
      "kind": "relationship",
      "label": "OrderItems.sku->Products.sku",
      "status": "approved",
      "confidence": 100,
      "decision": "accepted",
      "decided_by": "cli",
      "decided_at": 1797498300000
    }
  ],
  "truncated": true
}
```

## `execute_query`

Runs one read-only SQL statement on a source of the bound workspace as an agent query of the bound session, waits for it to end and answers its query, its artifact, its columns, its row count and a preview of its first rows.
The daemon records it as any query of the session is recorded: an SQL block, its query, and, once it completes, its artifact and the Table block that shows it, each with an event every attached client receives.
Each of these records and events carries the attribution the daemon recorded: the principal it authenticated, the local owner or the enrolled device of this server, the bound workspace and session, and the client name and version the agent reported in its MCP handshake, marked as reported by the client.
The artifact's provenance names the same attribution, the session and the query.
A server bound to an Agent block names the block in the request, and the daemon, which checks that it is an Agent block of the bound session, records it as the `origin_block_id` of the artifact's provenance and of its `artifact.created` event; a server bound to none names no block, and the `origin_block_id` is null.
The statement runs through the daemon's execution path and the read-only check of the source's connector, under the workspace's query policy ([README.md](README.md), "Queries and the query policy").

- A write, such as an `INSERT`, `UPDATE`, `DELETE`, `DROP` or `CREATE`, or several statements in one, fails with `read_only`: the query is recorded as failed, no artifact or Table block is kept, and the source is unchanged.
- A result past the policy's rows or bytes is kept cut at the policy's limit, and the answer says `artifact_truncated: true`.
- A statement that runs past the policy's timeout fails with `statement_timeout` and keeps nothing.
- A source the policy does not allow is refused with `policy_denied` before anything is recorded.
- A statement the source refuses fails with `query_failed`, and a source the daemon cannot open with `source_unavailable`.

`idempotency_key` is the agent's: the server sends it to the daemon as the idempotency key of the request.
A call with the same key and the same arguments, from the same principal and client, answers the same query and records nothing more, whether the first call completed or not; the same key with another statement or source is refused with `idempotency_key_reused`.
The server waits up to 60 seconds for the query to end; a query that is still queued or running then is the tool error `query_still_running`, which names the query, and calling again with the same key and arguments waits for that same query again.

<!-- schema: execute_query -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "statement": {
      "type": "string",
      "minLength": 1,
      "description": "One read-only SQL statement in the source's dialect, such as a SELECT."
    },
    "idempotency_key": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128,
      "pattern": "^[!-~]+$",
      "description": "A key the agent chooses for this query, 1 to 128 printable ASCII characters without a space, new for each new query. Calling again with the same key and arguments, such as after query_still_running, answers the same query."
    }
  },
  "required": ["source_id", "statement", "idempotency_key"],
  "additionalProperties": false
}
```

Caps: the items are `rows`, the preview, at most 50 rows, and fewer when `--max-items` or `--max-bytes` cut them; the artifact keeps every row the query policy allows, which `inspect_artifact` reads.

| Field | Type | Meaning |
| --- | --- | --- |
| `query_id` | string | The query, `qry_...`. |
| `sql_block_id` | string | The SQL block that holds the statement, `blk_...`. |
| `artifact_id` | string | The artifact that keeps the result, `art_...`, for `inspect_artifact`. |
| `table_block_id` | string | The Table block that shows the artifact, `blk_...`. |
| `columns` | array | The result's columns in their order: `name` and `type`, the Arrow type the daemon reports, such as `Int64`, `Float64` or `Utf8`. |
| `row_count` | integer | The rows the artifact keeps. |
| `artifact_truncated` | boolean | Whether the query policy, or the daemon's own artifact caps, cut the result, so the artifact keeps fewer rows than the statement returned. |
| `rows` | array | The first rows of the artifact, each an array with one value per column: `null`, a boolean, a number, a string, or an array for a list. A real that is not a number is the string `NaN`, `Infinity` or `-Infinity`; a decimal, a date, a time, a timestamp, an interval and a blob are strings, such as `"49.90"`, `"2026-03-01"`, `"2026-03-01T09:30:00.123456Z"`, `"P1DT2H"` or `"x'89500a'"`. |
| `truncated` | boolean | Whether the preview holds fewer rows than the artifact. |

<!-- example-call: execute_query -->
```json
{
  "name": "execute_query",
  "arguments": {
    "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
    "statement": "SELECT id, region, placed_at, total FROM Orders ORDER BY id",
    "idempotency_key": "orders-by-id-1"
  }
}
```

With `--max-items 2`, the first two of the four rows:

<!-- example-result: execute_query -->
```json
{
  "query_id": "qry_01jfz8w4d5e6f7g8h9j0k1m2n3",
  "sql_block_id": "blk_01jfz8w4d5e6f7g8h9j0k1m2n4",
  "artifact_id": "art_01jfz8m7r1n5c2h3k4p5q6r7sd",
  "table_block_id": "blk_01jfz8w4d5e6f7g8h9j0k1m2n5",
  "columns": [
    {"name": "id", "type": "Int64"},
    {"name": "region", "type": "Utf8"},
    {"name": "placed_at", "type": "Utf8"},
    {"name": "total", "type": "Float64"}
  ],
  "row_count": 4,
  "artifact_truncated": false,
  "rows": [
    [1, "EU", "2024-03-01 10:00:00", 48.95],
    [2, "US", "2024-03-02 11:00:00", 12.0]
  ],
  "truncated": true
}
```

## `inspect_artifact`

Reads a page of the rows of an artifact of the bound workspace, such as the result of `execute_query`: the rows from `offset`, at most `limit` of them, with the artifact's columns, its row count and the offset of the next page.
It reads the artifact the daemon keeps, through the protocol's artifact operations, and records nothing.
An artifact of another workspace is refused with `unknown_artifact`, with the same message as an artifact no one has, and so is a deleted one.

<!-- schema: inspect_artifact -->
```json
{
  "type": "object",
  "properties": {
    "artifact_id": {
      "type": "string",
      "description": "The ID of an artifact of the bound workspace, as execute_query gives it, such as art_01jfz8m7r1n5c2h3k4p5q6r7sd."
    },
    "offset": {
      "type": "integer",
      "minimum": 0,
      "description": "The index of the first row of the page, from 0; 0 when absent."
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 200,
      "description": "The most rows of the page, 50 when absent."
    }
  },
  "required": ["artifact_id"],
  "additionalProperties": false
}
```

Caps: the items are `rows`, at most `limit` rows, and fewer when `--max-items` or `--max-bytes` cut them; the page continues at `next_offset` either way.

| Field | Type | Meaning |
| --- | --- | --- |
| `artifact_id` | string | The artifact. |
| `columns` | array | Its columns in their order: `name` and `type`, as `execute_query` answers them. |
| `row_count` | integer | The rows it keeps. |
| `offset` | integer | The index of the page's first row. |
| `rows` | array | The page's rows, each an array with one value per column, written as `execute_query` writes them; none for an offset at or past the end. |
| `next_offset` | integer or null | The index of the first row after the page, to read on from; null when the page reaches the last row. |
| `truncated` | boolean | Whether a cap cut the page, so it holds fewer rows than `limit` asked for and the artifact has from `offset`. |

<!-- example-call: inspect_artifact -->
```json
{"name": "inspect_artifact", "arguments": {"artifact_id": "art_01jfz8m7r1n5c2h3k4p5q6r7sd", "offset": 2, "limit": 2}}
```

<!-- example-result: inspect_artifact -->
```json
{
  "artifact_id": "art_01jfz8m7r1n5c2h3k4p5q6r7sd",
  "columns": [
    {"name": "id", "type": "Int64"},
    {"name": "region", "type": "Utf8"},
    {"name": "placed_at", "type": "Utf8"},
    {"name": "total", "type": "Float64"}
  ],
  "row_count": 4,
  "offset": 2,
  "rows": [
    [3, "EU", "2024-03-05 16:45:00", null],
    [4, "APAC", "2024-04-01 07:30:00", 43.7]
  ],
  "next_offset": null,
  "truncated": false
}
```

## `propose_semantic_correction`

Proposes a verdict on one relationship of a source's graph, `accepted` when the relationship holds or `rejected` when it does not, and waits for a person to decide.
The relationship is named by its key, as `list_relationships` gives it.
The daemon records the proposal as a pending approval of the bound session, attributed as `execute_query` is: the principal it authenticated, the bound workspace and session, and the client label the agent reported, marked as reported by the client.
It changes nothing in the graph: the relationship keeps its status, and `get_verified_knowledge` holds no decision for it while the approval is pending.

A person decides with `noetaxis daemon approval approve` or `deny`, on the daemon's machine as the local owner or on an enrolled device; no tool of this server lists, shows or decides an approval, so an agent cannot settle its own proposal.
Only an approval makes the daemon record the verdict, through the graph's one decision path, with the person as the decider: the relationship's status becomes `approved`, and `get_verified_knowledge` shows it with the proposed `decision` and `decided_by` naming the decider and the approval, such as `local-owner via apr_...` or `device:dev_... via apr_...`.
A denial changes nothing, and neither does the workspace's approval timeout, which only ever denies: 300000 ms by default, set by an administrator with `noetaxisd workspace approvals set <WORKSPACE_ID> --timeout-ms <N>`.

The call answers once the approval is settled, with its outcome:

- `approved`: a person approved it, and the graph holds the verdict;
- `denied`: a person denied it, and the graph is unchanged;
- `timed_out`: no one decided within the approval timeout, which denied it, and the graph is unchanged.

A denial and a timeout are answers, not tool errors.
The server reads the approval with pauses from 10 ms to 250 ms, so the call answers within a fraction of a second of the decision, and waits at most the approval's own timeout and 5 seconds more; an approval still pending then, which only a daemon that did not run its timeout leaves, is the tool error `approval_still_pending`.

`idempotency_key` is the agent's, as for `execute_query`: a call with the same key and the same arguments, from the same principal and client, reaches the same approval, records nothing more and waits for it again, or answers its outcome at once once it is settled; the same key with other arguments is refused with `idempotency_key_reused`.
A refused proposal records nothing and is a tool error: `unknown_source` for a source that is not one of the bound workspace's, `source_not_discovered` for a source never discovered, `unknown_relationship` for a key that names no relationship of the source's latest discovery, `invalid_request` for a reason the daemon does not take, `session_closed` for a closed bound session and `shutting_down` while the daemon stops.
A daemon lost while the call waits is `daemon_unreachable`, and the approval stays as the daemon left it.

<!-- schema: propose_semantic_correction -->
```json
{
  "type": "object",
  "properties": {
    "source_id": {
      "type": "string",
      "description": "The ID of a source of the bound workspace, as list_sources gives it, such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
    },
    "relationship_key": {
      "type": "string",
      "minLength": 1,
      "description": "The relationship's key as list_relationships gives it, such as Shipments.order_id->Orders.id."
    },
    "verdict": {
      "type": "string",
      "enum": ["accepted", "rejected"],
      "description": "accepted when the relationship holds, rejected when it does not."
    },
    "reason": {
      "type": "string",
      "maxLength": 1024,
      "description": "Why the verdict holds, for the person who decides: at most 1024 bytes without a control character."
    },
    "idempotency_key": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128,
      "pattern": "^[!-~]+$",
      "description": "A key the agent chooses for this proposal, 1 to 128 printable ASCII characters without a space, new for each new proposal. Calling again with the same key and arguments, such as after the MCP client stopped waiting, reaches the same approval."
    }
  },
  "required": ["source_id", "relationship_key", "verdict", "idempotency_key"],
  "additionalProperties": false
}
```

Caps: the result answers one outcome and has no items, so the items cap does not apply; its compact JSON text is far below the lowest bytes cap, 256 bytes, for a relationship key of a usual length, and a result past the bytes cap is `result_too_large`.
The `reason` is at most 1024 bytes, which the daemon checks, and it is shown to the person who decides, not answered.

| Field | Type | Meaning |
| --- | --- | --- |
| `approval_id` | string | The approval, `apr_...`, which `noetaxis daemon approval show` prints. |
| `outcome` | string | `approved`, `denied` or `timed_out`. |
| `decided_by` | object | Who or what decided, by `kind`: `local_owner`; `device`, with the `device_id` of the enrolled device; or `timeout`. |
| `source_id` | string | The source whose graph holds the relationship. |
| `relationship_key` | string | The relationship's key. |
| `verdict` | string | The proposed verdict, `accepted` or `rejected`, which the graph holds only after `approved`. |
| `truncated` | boolean | Always false: nothing of the result can be dropped. |

<!-- example-call: propose_semantic_correction -->
```json
{
  "name": "propose_semantic_correction",
  "arguments": {
    "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
    "relationship_key": "Shipments.order_id->Orders.id",
    "verdict": "accepted",
    "reason": "every Shipments.order_id value matches an Orders.id value",
    "idempotency_key": "shipments-orders-1"
  }
}
```

After the local owner ran `noetaxis daemon approval approve apr_01jfz8x1a2b3c4d5e6f7g8h9j0` while the call waited:

<!-- example-result: propose_semantic_correction -->
```json
{
  "approval_id": "apr_01jfz8x1a2b3c4d5e6f7g8h9j0",
  "outcome": "approved",
  "decided_by": {"kind": "local_owner"},
  "source_id": "src_01jfz8v7c8d9e0f1g2h3j4k5m6",
  "relationship_key": "Shipments.order_id->Orders.id",
  "verdict": "accepted",
  "truncated": false
}
```

## `permission_prompt`

Answers Claude Code's request to use a tool in the Agent block the server runs for.
Only a server launched with `--agent-block` declares it, as the run-local MCP configuration of an Agent block launches `noetaxis mcp`, and the arguments of each of the block's turns name it to Claude Code as `--permission-prompt-tool mcp__noetaxis__permission_prompt` ([ADR 0041](../decisions/0041-claude-code-adapter.md)).
Claude Code calls it before it uses a tool it would otherwise ask a person about; an agent has no reason to call it itself, and its answer gives nothing but the decision.

The server sends the request to the daemon as a permission request of the bound block, `POST /v1/agent-blocks/{block_id}/permission-requests` of [session protocol version 1](../protocol/v1.md) ("Tool permissions"), with the idempotency key `permission-<BLOCK_ID>-<TOOL_USE_ID>`.
The daemon records the request in the block's transcript and decides it by the tool's name and the workspace's approval policy alone; nothing in the input or in any message changes the outcome:

- a tool the workspace's Claude Code allow list names is allowed at once, with no approval and no `approval.requested` event;
- any other tool waits for an approval of the action `claude_code_tool`, which names the block, the tool and its input: a person approves or denies it with `noetaxis daemon approval approve` or `deny`, on the daemon's machine or an enrolled device, or the workspace's approval timeout denies it.

The call answers allow only for a tool on the allow list or an approved one.
Every other end is a denial, never a tool error and never an allow: a person's denial, the approval timeout, arguments the server cannot read, a request without `tool_use_id`, a block that runs no turn, a daemon that refuses the request or cannot be reached, and an approval still pending past the server's wait, the approval's own timeout and 5 seconds.
The message of a denial says why: the approval and who denied it, or the error's code and message.
The daemon appends the outcome to the block's transcript once the approval is settled; an administrator sets the allow list with `noetaxisd workspace approvals set <WORKSPACE_ID> --allow-tool <NAME>`.

<!-- schema: permission_prompt -->
```json
{
  "type": "object",
  "properties": {
    "tool_name": {
      "type": "string",
      "minLength": 1,
      "description": "The name of the tool Claude Code asks to use, such as Bash or mcp__noetaxis__execute_query."
    },
    "input": {
      "type": "object",
      "description": "The input Claude Code would call the tool with."
    },
    "tool_use_id": {
      "type": "string",
      "minLength": 1,
      "description": "The ID of the tool call, under which the daemon records the request and its outcome; a request without it is denied."
    }
  },
  "required": ["tool_name", "input"]
}
```

Caps: the answer is the one Claude Code reads from a permission prompt tool, not a bounded result: it has no items and no `truncated`, and an allow holds the tool's input whole, as Claude Code sent it, so the bytes cap does not apply to it.
The answer is the JSON text of the result's one text content, and the result has no structured content, which Claude Code 2.1.353 refuses in a permission answer.
The daemon keeps at most 16384 bytes of the input's JSON text in the transcript and the approval, flagged when it was cut.

| Field | Type | Meaning |
| --- | --- | --- |
| `behavior` | string | `allow` or `deny`. |
| `updatedInput` | object | With `allow` only: the input Claude Code gave, unchanged, which it calls the tool with. |
| `message` | string | With `deny` only: why the tool may not be used. |

<!-- example-call: permission_prompt -->
```json
{
  "name": "permission_prompt",
  "arguments": {
    "tool_name": "Read",
    "input": {"file_path": "notes/regions.md"},
    "tool_use_id": "toolu_01P4q5R6s7T8v9W0x1Y2z3A4"
  }
}
```

`Read` is on the workspace's allow list, so the call answers at once:

<!-- example-result: permission_prompt -->
```json
{
  "behavior": "allow",
  "updatedInput": {"file_path": "notes/regions.md"}
}
```

<!-- example-call: permission_prompt -->
```json
{
  "name": "permission_prompt",
  "arguments": {
    "tool_name": "Bash",
    "input": {"command": "ls data", "description": "List the data files"},
    "tool_use_id": "toolu_01N3p4Q5r6S7t8V9w0X1y2Z3"
  }
}
```

`Bash` is not, so the call waits for its approval; after the local owner ran `noetaxis daemon approval deny apr_01jfz94c7d8e9f0g1h2j3k4m5n` while it waited:

<!-- example-result: permission_prompt -->
```json
{
  "behavior": "deny",
  "message": "approval apr_01jfz94c7d8e9f0g1h2j3k4m5n was denied"
}
```
