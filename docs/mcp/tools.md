# The tools of noetaxis mcp

`noetaxis mcp` declares nine tools, in this order: `list_sources`, `describe_schema`, `describe_table`, `list_relationships`, `get_semantic_model`, `resolve_term`, `list_metrics`, `validate_sql` and `get_verified_knowledge`.
Every one of them only reads, and each is declared read-only, non-destructive, idempotent and closed-world in its annotations.
[README.md](README.md) describes how to launch the server, the result and its caps, and the error shape.

## Rules every tool follows

Each tool's input schema is a JSON Schema object that names its properties and allows no other (`additionalProperties: false`).
Arguments that do not fit it are the tool error `invalid_arguments`.
Every tool but `list_sources` takes a `source_id`, the ID of a source of the bound workspace as `list_sources` gives it.
It first lists the bound workspace's sources and refuses any other ID with `unknown_source`, with the same message whether no source has the ID or a source of another workspace has it.
The tools that read a source's graph answer its latest recorded discovery, and refuse a source that was never discovered with `source_not_discovered`; `validate_sql` needs no discovery.

Every successful result is one JSON object with its fields, one array of items and the boolean `truncated`.
Two caps bound it, the same for every tool: at most 200 items by default (`--max-items`, from 1 to 200) and at most 65536 bytes of compact JSON text by default (`--max-bytes`, from 256 to 65536).
The server keeps the longest prefix of the items that fits both caps, and `truncated` is true exactly when it dropped one.
No tool returns rows in this milestone, so no tool has a rows cap.

## The examples

The examples call a server bound to the workspace `ws_01jfz8m7r1n5c2h3k4p5q6r7s8` and its session `ses_01jfz8n2a7b8c9d0e1f2g3h4j5`, which hold two discovered sources:

- `shop`, ID `src_01jfz8v7c8d9e0f1g2h3j4k5m6`, a SQLite database with the tables `Customers`, `OrderItems`, `Orders`, `Products` and `Shipments`, three declared foreign keys and one inferred relationship;
- `activity`, ID `src_01jfz8v2b3c4d5e6f7g8h9j0k1`, a directory of CSV files `events`, `payments` and `users`.

They are the committed fixtures `crates/noetaxis-core/tests/fixtures/sample.db` and `fixtures/data`, and the test of these documents runs every example call against them.
Each example call is the `params` of a `tools/call` request; an example result is the structured content of the answer, also its text content as compact JSON.
An example says when the server was started with a lowered cap.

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
Status `approved` comes only from a decision on the graph, through `noetaxis graph accept` or `noetaxis graph reject` or an import of decisions; no tool writes it.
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
