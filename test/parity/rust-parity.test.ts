/**
 * Parity check: the Rust `noetaxis` binary against the frozen TypeScript oracle.
 *
 * Run from the repository root:
 *
 *   cargo build -p noetaxis-cli && node --import tsx --test test/parity/rust-parity.test.ts
 *
 * Schemas and query rows are compared live on fixtures/data/{users,payments,events}.csv.
 * Column profiles, inferred relationships and the semantic model are compared
 * live on every data file of fixtures/data, evals/dataset and evals/dataset-hard.
 * The semantic model comparison covers each entity's name and table in order, its
 * synonyms, every dimension (name, column, kind, grain, values), every measure
 * (name, agg, column, grain) and its belongsTo, hasMany and hasOne.
 * The oracle side is the code in src/ itself, in memory, writing nothing:
 * `loadFolder` for discovery, `db.query` for rows, `profileTable` for profiles,
 * `discoverRelationships` with `relationshipKey` for relationships, each
 * dataset in its own database, and `buildSemanticModel` over the loaded table
 * names, those profiles and those relationships for the semantic model.
 * The Rust side is the built binary `target/debug/noetaxis`, spawned without a
 * shell: `schema`, `query`, `profile`, `discover` and `model`.
 * The keys `profile` and `discover` print beyond the oracle's shape (exactness,
 * sample size, observations, relationship kind, provenance and observation
 * time) are checked to hold the values every dataset here must give, all exact,
 * no sample, no observation and every relationship inferred, then removed.
 * `profile`, `discover` and `model` get a dataset's files in the order of the
 * oracle's loaded tables, so both sides iterate candidates, and break ties, alike.
 *
 * Both sides are parsed into the same typed values and compared with
 * `assert.deepStrictEqual`.
 * The only normalizations and tolerated differences are the entries of
 * INTENDED_DIFFERENCES below, each of which counts a hit only when it really
 * changed or dropped something, and the last test fails on an entry that was
 * never hit, so the list cannot go stale.
 * Any other difference reaches `assert.deepStrictEqual` and fails with its diff.
 *
 * This file sits in test/parity/ so that `npm run test:cli` (test/*.test.ts)
 * and the Node CI job, which has no Rust toolchain, do not run it.
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync } from "node:fs";
import path from "node:path";
import test, { after, before } from "node:test";
import { fileURLToPath } from "node:url";
import { discoverRelationships, relationshipKey } from "../../src/core/discovery/relationships";
import { buildSemanticModel } from "../../src/core/discovery/semantic-model";
import type { TableProfile } from "../../src/core/types";
import type { Relationship } from "../../src/core/types/discovery";
import { createNodeDb, type NodeDb } from "../../src/engine/duckdb/connection";
import { loadFolder, type LoadFolderResult } from "../../src/engine/duckdb/load";
import { profileTable } from "../../src/engine/duckdb/profile";

// ---- Intended differences ----------------------------------------------------

/** The DuckDB version each side reports for `select version()`, checked live. */
const ORACLE_ENGINE_VERSION = "v1.5.3";
const RUST_ENGINE_VERSION = "v2.0.1";

interface IntendedDifference {
  id: string;
  where: string;
  what: string;
  why: string;
}

const INTENDED_DIFFERENCES = [
  {
    id: "schema-qualifier",
    where: "discovery (noetaxis schema)",
    what: 'Rust names each table with its schema, as "main"."users"; the oracle names it users. The schema main is dropped.',
    why: "The Rust metadata model is source, schema, table for every connector; the oracle loads files into one flat namespace.",
  },
  {
    id: "schema-identifier-quoting",
    where: "discovery (noetaxis schema)",
    what: 'Rust prints table and column names double-quoted, with embedded quotes doubled; the oracle gives plain strings. The quotes are removed.',
    why: "The Rust schema output quotes every identifier so that a space or a dot in a name cannot be read as a separator.",
  },
  {
    id: "schema-column-position",
    where: "discovery (noetaxis schema)",
    what: "Rust prints the 1-based position of each column; the oracle gives the columns in array order. The position is checked against the array index, then dropped.",
    why: "The Rust column metadata carries an explicit ordinal; the oracle's DESCRIBE result is ordered and has none.",
  },
  {
    id: "schema-nullability",
    where: "discovery (noetaxis schema)",
    what: "Rust prints NULL or NOT NULL for each column; the oracle's column info has a name and a type only. The nullability is dropped.",
    why: "The oracle's loadFolder keeps only column_name and column_type from DESCRIBE, so it has nothing to compare it with.",
  },
  {
    id: "query-text-quoting",
    where: "query rows (noetaxis query)",
    what: "Rust prints text as a single-quoted SQL string with embedded quotes doubled; the oracle gives JS strings. The quotes are removed.",
    why: "The Rust query output is plain text in which a quoted string, a bare NULL and a bare number must stay distinguishable.",
  },
  {
    id: "query-real-rendering",
    where: "query rows (noetaxis query)",
    what: "Rust prints an integral DOUBLE with a fraction, as 42.0; the oracle gives the JS number 42. Both are read as the same double.",
    why: "The Rust output marks a real with a fractional part so that it cannot be read as an integer; a JS number has no such mark.",
  },
  {
    id: "query-unordered-row-order",
    where: "query rows without ORDER BY",
    what: "Rows of a query without ORDER BY are sorted on both sides and compared as a multiset.",
    why: "SQL defines no row order without ORDER BY, so the order is not part of the result either engine promises.",
  },
  {
    id: "engine-version",
    where: "select version()",
    what: `The oracle runs DuckDB ${ORACLE_ENGINE_VERSION} (@duckdb/node-api) and Rust runs DuckDB ${RUST_ENGINE_VERSION} (the bundled duckdb crate); the two values are replaced by one placeholder.`,
    why: "The oracle is frozen with its Node binding, while the Rust core pins its own bundled engine (docs/decisions/0007-embedded-duckdb.md).",
  },
  {
    id: "profile-generated-at",
    where: "table profiles (noetaxis profile)",
    what: "The oracle's profileTable stamps each table profile with generatedAt, the caller's clock in milliseconds; Rust prints no timestamp. The oracle's generatedAt is checked to be a number, then dropped.",
    why: "A timestamp differs on every run, so the Rust output leaves it out to stay byte-identical across runs (docs/decisions/0010-intelligence-engine-boundary.md).",
  },
  {
    id: "relationship-order",
    where: "inferred relationships (noetaxis discover) and the associations of the semantic model (noetaxis model)",
    what: "Rust orders relationships by confidence descending, then by key ascending; the oracle orders by confidence only and keeps its map insertion order among equal confidences. The oracle's list is put in the Rust order before the ordered comparison, and the oracle's buildSemanticModel gets that reordered list, which also fixes the order of belongsTo, hasMany and hasOne; the association lists themselves are never sorted.",
    why: "A documented total order makes the output independent of insertion order inside discovery; the set of relationships and every field of each are unchanged (docs/decisions/0010-intelligence-engine-boundary.md).",
  },
  {
    id: "model-generated-at",
    where: "semantic model (noetaxis model)",
    what: "The oracle's buildSemanticModel stamps the model with generatedAt, the caller's clock in milliseconds; Rust prints no timestamp. The oracle's generatedAt is checked to be a number, then dropped.",
    why: "A timestamp differs on every run, so the Rust output leaves it out to stay byte-identical across runs (docs/decisions/0010-intelligence-engine-boundary.md).",
  },
  {
    id: "profile-table-exactness",
    where: "table profiles (noetaxis profile)",
    what: "Rust prints rowCountExactness and sampleSize for each table; the oracle has neither. rowCountExactness is checked to be exact and sampleSize null, since every dataset here is under the default row budget, then both are dropped.",
    why: "Rust profiles a table over its row budget on a sample and marks how the row count was obtained; the oracle always reads the whole table (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "profile-column-exactness",
    where: "column profiles (noetaxis profile)",
    what: "Rust prints an exactness object for each column, one marker per statistic; the oracle has none. Every marker is checked to be exact, then the object is dropped.",
    why: "A column of a sampled table has sampled statistics, and the output says so per statistic; the oracle never samples (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "profile-observations",
    where: "profile document (noetaxis profile)",
    what: "Rust prints a top-level observations list beside the tables; the oracle returns profiles only. The list is checked to be empty, then dropped.",
    why: "Rust reports a table or column it cannot read, such as one its role may not select, instead of failing the run; the oracle fails on any error, and no data file here has one (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "relationship-kind",
    where: "relationships (noetaxis discover)",
    what: "Rust prints kind, declared or inferred, for each relationship; the oracle infers only and has no kind. kind is checked to be inferred, since data files declare no foreign key, then dropped.",
    why: "Rust reports the foreign keys a database declares apart from the inferred edges (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "relationship-provenance",
    where: "relationships (noetaxis discover)",
    what: "Rust prints provenance, its source and constraint name, for each relationship; the oracle has none. It is checked to be source inference with constraint null, then dropped.",
    why: "Rust records where a relationship comes from: a constraint, inference or a verdicts override (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "relationship-observed-at",
    where: "relationships (noetaxis discover)",
    what: "Rust prints observedAt, the time of the run in Unix milliseconds, for each relationship; the oracle's relationships carry no time. It is checked to be one integer for every relationship of the run, then dropped.",
    why: "A relationship records when it was observed; a timestamp differs on every run, so it cannot be compared (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
  {
    id: "discover-observations",
    where: "discover document (noetaxis discover)",
    what: "Rust prints a top-level observations list beside the relationships; the oracle returns relationships only. The list is checked to be empty, then dropped.",
    why: "Rust reports what profiling could not read and the declared keys it could not report instead of failing the run; no data file here has one (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
  },
] as const satisfies readonly IntendedDifference[];

type DifferenceId = (typeof INTENDED_DIFFERENCES)[number]["id"];

const hits = new Map<DifferenceId, number>();

/** Record that an intended difference really changed or dropped something. */
function hit(id: DifferenceId): void {
  hits.set(id, (hits.get(id) ?? 0) + 1);
}

// ---- Typed values --------------------------------------------------------------

type Value =
  | { kind: "null" }
  | { kind: "bool"; value: boolean }
  | { kind: "int"; value: bigint }
  | { kind: "real"; value: number }
  | { kind: "text"; value: string };

interface Result {
  columns: string[];
  rows: Value[][];
}

interface Table {
  name: string;
  columns: { name: string; type: string }[];
}

// ---- Rust side -------------------------------------------------------------------

/**
 * The repository root, from this file's own location, so the check does not depend
 * on the working directory it is started from. The binary runs there and gets the
 * fixture paths relative to it, so its output holds no machine-specific path.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const FIXTURES = "fixtures/data";
const BINARY = path.join(ROOT, "target", "debug", process.platform === "win32" ? "noetaxis.exe" : "noetaxis");

function noetaxis(args: string[]): string {
  if (!existsSync(BINARY)) {
    throw new Error(
      `The Rust binary ${BINARY} is missing: run \`cargo build -p noetaxis-cli\` in ${ROOT} first.`
    );
  }
  return execFileSync(BINARY, args, { cwd: ROOT, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
}

function fixture(stem: string): string {
  return `${FIXTURES}/${stem}.csv`;
}

/** A double-quoted identifier of the schema output, unquoted. */
function unquoteIdentifier(quoted: string): string {
  const match = /^"((?:[^"]|"")*)"$/.exec(quoted);
  assert.ok(match, `not a quoted identifier: ${quoted}`);
  hit("schema-identifier-quoting");
  return match[1].replaceAll('""', '"');
}

const IDENT = '"(?:[^"]|"")*"';
const TABLE_LINE = new RegExp(`^table (${IDENT})\\.(${IDENT})$`);
const COLUMN_LINE = new RegExp(`^  (\\d+) (${IDENT}) (.+?) (NOT NULL|NULL)$`);

/** Parse the one table block `noetaxis schema <file>` prints for a data file. */
function parseRustSchema(output: string): Table {
  const lines = output.split("\n");
  assert.equal(lines.pop(), "", "the schema output ends with a newline");
  const header = TABLE_LINE.exec(lines[0] ?? "");
  assert.ok(header, `unexpected first schema line: ${lines[0]}`);
  const schema = unquoteIdentifier(header[1]);
  let name = unquoteIdentifier(header[2]);
  if (schema === "main") {
    hit("schema-qualifier");
  } else {
    name = `${schema}.${name}`;
  }
  const columns = lines.slice(1).map((line, index) => {
    const column = COLUMN_LINE.exec(line);
    assert.ok(column, `unexpected schema line: ${line}`);
    assert.equal(Number(column[1]), index + 1, `position of column line: ${line}`);
    hit("schema-column-position");
    hit("schema-nullability");
    return { name: unquoteIdentifier(column[2]), type: column[3] };
  });
  return { name, columns };
}

/** Parse one field of the `noetaxis query` output into a typed value. */
function parseRustField(field: string): Value {
  if (field === "NULL") return { kind: "null" };
  if (field === "true" || field === "false") return { kind: "bool", value: field === "true" };
  const text = /^'((?:[^']|'')*)'$/.exec(field);
  if (text) {
    hit("query-text-quoting");
    return { kind: "text", value: text[1].replaceAll("''", "'") };
  }
  if (/^-?\d+$/.test(field)) return { kind: "int", value: BigInt(field) };
  if (/^-?\d+(\.\d+)?(e[+-]?\d+)?$/i.test(field)) {
    const value = Number(field);
    if (String(value) !== field) hit("query-real-rendering");
    return { kind: "real", value };
  }
  throw new Error(`unparsed field of the Rust query output: ${field}`);
}

function parseRustQuery(output: string): Result {
  const lines = output.split("\n");
  assert.equal(lines.pop(), "", "the query output ends with a newline");
  const [header, ...rows] = lines;
  assert.ok(header !== undefined, "the query output has a header line");
  const columns = header.split("\t");
  return {
    columns,
    rows: rows.map((line) => {
      const fields = line.split("\t");
      assert.equal(fields.length, columns.length, `field count of row: ${line}`);
      return fields.map(parseRustField);
    }),
  };
}

function rustQuery(stems: string[], sql: string): Result {
  return parseRustQuery(noetaxis(["query", ...stems.map(fixture), sql]));
}

// ---- Oracle side -----------------------------------------------------------------

let db: NodeDb;
let loaded: LoadFolderResult;

before(async () => {
  db = await createNodeDb();
  loaded = await loadFolder(path.join(ROOT, FIXTURES), db.runner);
});

after(() => {
  db.close();
});

function oracleValue(value: unknown): Value {
  if (value === null) return { kind: "null" };
  if (typeof value === "boolean") return { kind: "bool", value };
  if (typeof value === "bigint") return { kind: "int", value };
  if (typeof value === "number") return { kind: "real", value };
  if (typeof value === "string") return { kind: "text", value };
  throw new Error(`unsupported oracle value: ${String(value)}`);
}

async function oracleQuery(sql: string): Promise<Result> {
  const result = await db.query(sql);
  return {
    columns: result.columns,
    rows: result.rows.map((row) => result.columns.map((column) => oracleValue(row[column]))),
  };
}

function oracleTable(name: string): Table {
  const table = loaded.tables.find((candidate) => candidate.name === name);
  assert.ok(table, `the oracle loaded no table ${name}`);
  return {
    name: table.name,
    columns: table.columns.map((column) => ({ name: column.name, type: column.type })),
  };
}

// ---- Comparison helpers ------------------------------------------------------------

function rowKey(row: Value[]): string {
  return JSON.stringify(row, (_key, value: unknown) =>
    typeof value === "bigint" ? value.toString() : value
  );
}

/** Sort rows as a multiset; record a hit when the order of the rows changed. */
function sortRows(result: Result): Result {
  const keys = result.rows.map(rowKey);
  const sorted = [...result.rows].sort((a, b) => {
    const left = rowKey(a);
    const right = rowKey(b);
    return left < right ? -1 : left > right ? 1 : 0;
  });
  if (sorted.map(rowKey).some((key, index) => key !== keys[index])) {
    hit("query-unordered-row-order");
  }
  return { columns: result.columns, rows: sorted };
}

// ---- Discovery -----------------------------------------------------------------------

const STEMS = ["events", "payments", "users"];

test("discovery: both sides find the same tables in fixtures/data", () => {
  const rustNames = STEMS.map((stem) => parseRustSchema(noetaxis(["schema", fixture(stem)])).name);
  const oracleNames = loaded.tables.map((table) => table.name).sort();
  assert.deepStrictEqual(rustNames.sort(), oracleNames);
});

for (const stem of STEMS) {
  test(`discovery: ${stem}.csv has the same columns, in order, with the same types`, () => {
    const rust = parseRustSchema(noetaxis(["schema", fixture(stem)]));
    assert.deepStrictEqual(rust, oracleTable(stem));
  });
}

// ---- Queries ---------------------------------------------------------------------------

interface QueryCase {
  name: string;
  stems: string[];
  sql: string;
  /** False for a query without ORDER BY, compared as a sorted multiset. */
  ordered: boolean;
}

const QUERIES: QueryCase[] = [
  {
    name: "users: every row",
    stems: ["users"],
    sql: "SELECT id, name, plan FROM users ORDER BY id",
    ordered: true,
  },
  {
    name: "payments: every row",
    stems: ["payments"],
    sql: "SELECT id, user_id, amount FROM payments ORDER BY id",
    ordered: true,
  },
  {
    name: "events: count per event type",
    stems: ["events"],
    sql: "SELECT event_type, count(*) AS n FROM events GROUP BY event_type ORDER BY event_type",
    ordered: true,
  },
  {
    name: "users without ORDER BY",
    stems: ["users"],
    sql: "SELECT plan, name FROM users",
    ordered: false,
  },
  {
    name: "join users and payments: total per user",
    stems: ["users", "payments"],
    sql:
      "SELECT u.name, count(*) AS payments, sum(p.amount) AS total, max(p.amount) AS largest " +
      "FROM users u JOIN payments p ON p.user_id = u.id GROUP BY u.name ORDER BY u.name",
    ordered: true,
  },
  {
    name: "join users and events: events per plan and type",
    stems: ["events", "users"],
    sql:
      "SELECT u.plan, e.event_type, count(*) AS n FROM events e JOIN users u ON u.id = e.user_id " +
      "GROUP BY u.plan, e.event_type ORDER BY u.plan, e.event_type",
    ordered: true,
  },
];

for (const query of QUERIES) {
  test(`query: ${query.name}`, async () => {
    const rust = rustQuery(query.stems, query.sql);
    const oracle = await oracleQuery(query.sql);
    if (query.ordered) {
      assert.deepStrictEqual(rust, oracle);
    } else {
      assert.deepStrictEqual(sortRows(rust), sortRows(oracle));
    }
  });
}

test("query: select version() differs only by the recorded engine versions", async () => {
  const sql = "SELECT version() AS version";
  const rust = rustQuery(["users"], sql);
  const oracle = await oracleQuery(sql);
  const placeholder: Value = { kind: "text", value: "<engine version>" };
  const recorded = (result: Result, version: string): boolean =>
    result.rows.length === 1 &&
    result.rows[0].length === 1 &&
    result.rows[0][0].kind === "text" &&
    result.rows[0][0].value === version;
  if (recorded(rust, RUST_ENGINE_VERSION) && recorded(oracle, ORACLE_ENGINE_VERSION)) {
    hit("engine-version");
    rust.rows[0][0] = placeholder;
    oracle.rows[0][0] = placeholder;
  }
  assert.deepStrictEqual(rust, oracle);
});

// ---- Profiles and relationships ------------------------------------------------------------

const DATASETS = ["fixtures/data", "evals/dataset", "evals/dataset-hard"];

/** A table profile without the oracle's timestamp, the shape `noetaxis profile` prints. */
type ComparedProfile = Omit<TableProfile, "generatedAt">;

/** A relationship with its key, the shape `noetaxis discover` prints. */
type ComparedRelationship = Relationship & { key: string };

interface OracleDataset {
  db: NodeDb;
  loaded: LoadFolderResult;
  profiles: TableProfile[];
  relationships: Relationship[];
}

const oracleDatasets = new Map<string, OracleDataset>();

before(async () => {
  for (const dataset of DATASETS) {
    const datasetDb = await createNodeDb();
    const datasetLoaded = await loadFolder(path.join(ROOT, dataset), datasetDb.runner);
    const profiles: TableProfile[] = [];
    for (const table of datasetLoaded.tables) {
      profiles.push(await profileTable(table, datasetDb.runner, Date.now()));
    }
    const relationships = await discoverRelationships(profiles, datasetDb.runner);
    oracleDatasets.set(dataset, { db: datasetDb, loaded: datasetLoaded, profiles, relationships });
  }
});

after(() => {
  for (const oracle of oracleDatasets.values()) oracle.db.close();
});

function oracleDataset(dataset: string): OracleDataset {
  const oracle = oracleDatasets.get(dataset);
  assert.ok(oracle, `the oracle did not load ${dataset}`);
  return oracle;
}

/**
 * The repository-relative path of each file the oracle loaded from `dataset`, in
 * the order of its loaded tables: the one file of the folder whose name without
 * its extension is the table name.
 */
function datasetFiles(dataset: string): string[] {
  const entries = readdirSync(path.join(ROOT, dataset), { withFileTypes: true });
  return oracleDataset(dataset).loaded.tables.map((table) => {
    const matches = entries.filter(
      (entry) => entry.isFile() && path.parse(entry.name).name === table.name
    );
    assert.equal(matches.length, 1, `files of ${dataset} named after table ${table.name}`);
    return `${dataset}/${matches[0].name}`;
  });
}

/** The JSON document `noetaxis <command>` prints for the files of `dataset`. */
function rustDocument(
  command: "profile" | "discover" | "model",
  dataset: string
): Record<string, unknown> {
  const output = noetaxis([command, ...datasetFiles(dataset)]);
  assert.ok(output.endsWith("}\n"), "the JSON output ends with one newline");
  const document: unknown = JSON.parse(output);
  assert.ok(document !== null && typeof document === "object" && !Array.isArray(document));
  return document as Record<string, unknown>;
}

/** The `field` of the JSON document `noetaxis <command>` prints for the files of `dataset`. */
function rustDocumentField(
  command: "profile" | "discover" | "model",
  field: string,
  dataset: string
): unknown {
  const document = rustDocument(command, dataset);
  assert.ok(field in document, `the ${command} document has ${field}`);
  return document[field];
}

/** `value` as a plain JSON object, for `what`. */
function jsonObject(value: unknown, what: string): Record<string, unknown> {
  assert.ok(value !== null && typeof value === "object" && !Array.isArray(value), `${what} is an object`);
  return value as Record<string, unknown>;
}

/**
 * The `field` list of `document`, after checking that its top-level observations
 * list is empty and dropping it; record a hit for `id` only when it was there.
 */
function withoutObservations(
  document: Record<string, unknown>,
  field: string,
  id: "profile-observations" | "discover-observations"
): unknown[] {
  const { observations, ...rest } = document;
  if ("observations" in document) {
    assert.deepStrictEqual(observations, [], `observations of the ${field} document`);
    hit(id);
  }
  const list = rest[field];
  assert.ok(Array.isArray(list), `${field} is a list`);
  return list;
}

/** Every statistic of a column read whole, as Rust marks it. */
const ALL_EXACT = {
  nullCount: "exact",
  distinctCount: "exact",
  min: "exact",
  max: "exact",
  avg: "exact",
  topValues: "exact",
};

/**
 * The Rust table profiles of `dataset` in the oracle's shape: the exactness
 * markers and sample size are checked to say the table was read whole, and the
 * observations to be empty, then dropped.
 */
function rustProfiles(dataset: string): unknown[] {
  const tables = withoutObservations(rustDocument("profile", dataset), "tables", "profile-observations");
  return tables.map((value, index) => {
    const table = jsonObject(value, `table ${index} of ${dataset}`);
    const { rowCountExactness, sampleSize, columns, ...compared } = table;
    if ("rowCountExactness" in table || "sampleSize" in table) {
      assert.equal(rowCountExactness, "exact", `rowCountExactness of ${String(table.tableName)}`);
      assert.equal(sampleSize, null, `sampleSize of ${String(table.tableName)}`);
      hit("profile-table-exactness");
    }
    assert.ok(Array.isArray(columns), `columns of ${String(table.tableName)} are a list`);
    return {
      ...compared,
      columns: columns.map((columnValue: unknown, position) => {
        const column = jsonObject(columnValue, `column ${position} of ${String(table.tableName)}`);
        const { exactness, ...comparedColumn } = column;
        if ("exactness" in column) {
          assert.deepStrictEqual(
            exactness,
            ALL_EXACT,
            `exactness of ${String(table.tableName)}.${String(column.name)}`
          );
          hit("profile-column-exactness");
        }
        return comparedColumn;
      }),
    };
  });
}

/**
 * The Rust relationships of `dataset` in the oracle's shape: kind, provenance
 * and observedAt are checked to be those of an inferred relationship of this
 * run, and the observations to be empty, then dropped.
 */
function rustRelationships(dataset: string): unknown[] {
  const relationships = withoutObservations(
    rustDocument("discover", dataset),
    "relationships",
    "discover-observations"
  );
  const stamps = new Set<unknown>();
  const compared = relationships.map((value, index) => {
    const relationship = jsonObject(value, `relationship ${index} of ${dataset}`);
    const { kind, provenance, observedAt, ...rest } = relationship;
    const what = String(relationship.key);
    if ("kind" in relationship) {
      assert.equal(kind, "inferred", `kind of ${what}`);
      hit("relationship-kind");
    }
    if ("provenance" in relationship) {
      assert.deepStrictEqual(provenance, { source: "inference", constraint: null }, `provenance of ${what}`);
      hit("relationship-provenance");
    }
    if ("observedAt" in relationship) {
      assert.ok(Number.isSafeInteger(observedAt), `observedAt of ${what} is an integer`);
      stamps.add(observedAt);
      hit("relationship-observed-at");
    }
    return rest;
  });
  assert.ok(stamps.size <= 1, `one observedAt for every relationship of ${dataset}`);
  return compared;
}

/** The oracle's table profile without its timestamp, which the Rust side does not print. */
function oracleProfile(profile: TableProfile): ComparedProfile {
  const { generatedAt, ...compared } = profile;
  assert.equal(typeof generatedAt, "number", `generatedAt of ${profile.tableName}`);
  hit("profile-generated-at");
  return compared;
}

/**
 * The oracle's relationships in the documented Rust order, confidence descending
 * and then key ascending; record a hit when that changed the oracle's order.
 */
function inRustOrder(relationships: ComparedRelationship[]): ComparedRelationship[] {
  const sorted = [...relationships].sort((a, b) =>
    a.confidence !== b.confidence
      ? b.confidence - a.confidence
      : a.key < b.key
        ? -1
        : a.key > b.key
          ? 1
          : 0
  );
  if (sorted.some((relationship, index) => relationship !== relationships[index])) {
    hit("relationship-order");
  }
  return sorted;
}

function oracleRelationship(relationship: Relationship): ComparedRelationship {
  return {
    key: relationshipKey(relationship),
    from: relationship.from,
    to: relationship.to,
    confidence: relationship.confidence,
    cardinality: relationship.cardinality,
    signals: relationship.signals,
  };
}

// ---- Semantic model ----------------------------------------------------------------------
//
// Both sides go through the same parser into the same typed shape.
// An optional key (grain, values, column) is copied only when present, so an absent
// key stays absent and a key present on one side only is a difference
// `assert.deepStrictEqual` reports.
// A key outside the compared shape fails the parser instead of being dropped.

interface ComparedDimension {
  name: string;
  column: string;
  kind: string;
  grain?: string;
  values?: string[];
}

interface ComparedMeasure {
  name: string;
  agg: string;
  column?: string;
  grain?: string;
}

interface ComparedEntity {
  name: string;
  table: string;
  synonyms: string[];
  dimensions: ComparedDimension[];
  measures: ComparedMeasure[];
  belongsTo: string[];
  hasMany: string[];
  hasOne: string[];
}

/** `value` as a plain object whose keys are all among `known`. */
function modelObject(value: unknown, known: readonly string[], what: string): Record<string, unknown> {
  assert.ok(value !== null && typeof value === "object" && !Array.isArray(value), `${what} is an object`);
  const record = value as Record<string, unknown>;
  const unknown = Object.keys(record).filter((key) => !known.includes(key));
  assert.deepStrictEqual(unknown, [], `keys of ${what} outside the compared shape`);
  return record;
}

function modelString(record: Record<string, unknown>, key: string, what: string): string {
  const value = record[key];
  assert.equal(typeof value, "string", `${what}.${key} is a string`);
  return value as string;
}

function modelStrings(record: Record<string, unknown>, key: string, what: string): string[] {
  const value = record[key];
  assert.ok(
    Array.isArray(value) && value.every((item) => typeof item === "string"),
    `${what}.${key} is a list of strings`
  );
  return [...(value as string[])];
}

function modelList(record: Record<string, unknown>, key: string, what: string): unknown[] {
  const value = record[key];
  assert.ok(Array.isArray(value), `${what}.${key} is a list`);
  return value;
}

function comparedDimension(value: unknown, what: string): ComparedDimension {
  const record = modelObject(value, ["name", "column", "kind", "grain", "values"], what);
  const dimension: ComparedDimension = {
    name: modelString(record, "name", what),
    column: modelString(record, "column", what),
    kind: modelString(record, "kind", what),
  };
  if ("grain" in record) dimension.grain = modelString(record, "grain", what);
  if ("values" in record) dimension.values = modelStrings(record, "values", what);
  return dimension;
}

function comparedMeasure(value: unknown, what: string): ComparedMeasure {
  const record = modelObject(value, ["name", "agg", "column", "grain"], what);
  const measure: ComparedMeasure = {
    name: modelString(record, "name", what),
    agg: modelString(record, "agg", what),
  };
  if ("column" in record) measure.column = modelString(record, "column", what);
  if ("grain" in record) measure.grain = modelString(record, "grain", what);
  return measure;
}

/** The entities of one side's semantic model in the compared shape, in order. */
function comparedEntities(entities: unknown, side: string): ComparedEntity[] {
  assert.ok(Array.isArray(entities), `the ${side} entities are a list`);
  return entities.map((value: unknown, index) => {
    const what = `${side} entity ${index}`;
    const record = modelObject(
      value,
      ["name", "table", "synonyms", "dimensions", "measures", "belongsTo", "hasMany", "hasOne"],
      what
    );
    return {
      name: modelString(record, "name", what),
      table: modelString(record, "table", what),
      synonyms: modelStrings(record, "synonyms", what),
      dimensions: modelList(record, "dimensions", what).map((dimension, position) =>
        comparedDimension(dimension, `${what} dimension ${position}`)
      ),
      measures: modelList(record, "measures", what).map((measure, position) =>
        comparedMeasure(measure, `${what} measure ${position}`)
      ),
      belongsTo: modelStrings(record, "belongsTo", what),
      hasMany: modelStrings(record, "hasMany", what),
      hasOne: modelStrings(record, "hasOne", what),
    };
  });
}

/**
 * The oracle's live semantic model of `dataset`, built from its loaded table names,
 * its relationships in the Rust order and its profiles, without its timestamp.
 */
function oracleModelEntities(dataset: string): ComparedEntity[] {
  const oracle = oracleDataset(dataset);
  const relationships = inRustOrder(oracle.relationships.map(oracleRelationship));
  const model = buildSemanticModel(
    oracle.loaded.tables.map((table) => table.name),
    relationships,
    Date.now(),
    oracle.profiles
  );
  const { generatedAt, entities } = model;
  assert.equal(typeof generatedAt, "number", `generatedAt of the model of ${dataset}`);
  hit("model-generated-at");
  return comparedEntities(entities, "oracle");
}

for (const dataset of DATASETS) {
  test(`profile: every table of ${dataset} has the same row count, columns and statistics`, () => {
    const rust = rustProfiles(dataset);
    const oracle = oracleDataset(dataset).profiles.map(oracleProfile);
    assert.deepStrictEqual(rust, oracle);
  });

  test(`discover: ${dataset} yields the same relationships with the same evidence`, () => {
    const rust = rustRelationships(dataset);
    const oracle = inRustOrder(oracleDataset(dataset).relationships.map(oracleRelationship));
    assert.deepStrictEqual(rust, oracle);
  });

  test(`model: ${dataset} yields the same entities, dimensions, measures and associations`, () => {
    const rust = comparedEntities(rustDocumentField("model", "entities", dataset), "Rust");
    const oracle = oracleModelEntities(dataset);
    assert.deepStrictEqual(rust, oracle);
  });
}

// ---- Registry ----------------------------------------------------------------------------

test("every intended difference was hit at least once", (t) => {
  const lines = [
    `Intended differences (${INTENDED_DIFFERENCES.length}), each with its reason:`,
    ...INTENDED_DIFFERENCES.flatMap((entry) => [
      `- ${entry.id} [${entry.where}]: ${entry.what}`,
      `  why: ${entry.why}`,
    ]),
  ];
  for (const line of lines) t.diagnostic(line);

  const stale = INTENDED_DIFFERENCES.filter((entry) => !hits.has(entry.id)).map(
    (entry) => entry.id
  );
  assert.deepStrictEqual(stale, [], "intended differences that no comparison exercised");
});
