/**
 * Import check: `.datactx` folders the frozen TypeScript oracle writes, imported
 * by the Rust `noetaxis` binary into a graph file.
 *
 * Run from the repository root:
 *
 *   cargo build -p noetaxis-cli && node --import tsx --test test/parity/datactx-import.test.ts
 *
 * For each of fixtures/data, evals/dataset and evals/dataset-hard, the top-level
 * data files are copied into a directory made with `fs.mkdtempSync` under
 * `os.tmpdir()`, never a `.datactx` folder, and the oracle runs as a child process,
 * `node --import tsx src/adapters/cli/index.ts inspect <copy>`, from the
 * repository root, which writes `<copy>/.datactx/`.
 * The built binary `target/debug/noetaxis`, spawned without a shell, then runs
 * `graph import-datactx <copy>/.datactx --graph <tmp>/g.db`, `graph show` and
 * `graph export`.
 * Every expectation is read at test time from the JSON files the oracle just
 * wrote, never from committed or hard-coded values:
 *
 * - `graph show` lists exactly the relationships of relationships.json, with
 *   the same from and to table and column, confidence and cardinality, each
 *   inferred with no decision, and the entities of semantic-model.json with
 *   the same name, table, belongsTo, hasMany and hasOne, in order;
 * - in the `graph export` document, every relationship, table, column, entity,
 *   dimension and measure node of the revision carries `importedFrom`, the
 *   name of the file it came from and that file's `generatedAt`.
 *
 * On evals/dataset-hard a second copy gets a verdicts.json in its `.datactx`
 * before `inspect`, with one accepted and one rejected key picked at test time
 * from the relationships of the first copy, and the committed
 * evals/glossary-hard.json copied unchanged as glossary.json after it.
 * Both keys are then approved with the matching decision, recorded by
 * verdicts.json, the rejected one although relationships.json no longer lists
 * it, every other relationship stays inferred, and the 12 glossary entries are
 * generated glossary terms naming their source and glossary.json.
 * A term-embeddings.json of arbitrary content, a file the import never reads,
 * changes neither the export nor the show output.
 *
 * The listing and the bytes of every copy, data files and `.datactx` alike, are
 * the same before and after each import, and the temporary directories are
 * removed at the end.
 * Nothing is skipped: a missing binary or a failing oracle run fails the test.
 *
 * This file sits in test/parity/ so that `npm run test:cli` (test/*.test.ts)
 * and the Node CI job, which has no Rust toolchain, do not run it.
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import test, { after } from "node:test";
import { fileURLToPath } from "node:url";

// ---- Paths and processes -----------------------------------------------------------

/**
 * The repository root, from this file's own location, so the check does not depend
 * on the working directory it is started from. The oracle and the binary run there.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const BINARY = path.join(ROOT, "target", "debug", process.platform === "win32" ? "noetaxis.exe" : "noetaxis");
const ORACLE_CLI = "src/adapters/cli/index.ts";

const DATASETS = ["fixtures/data", "evals/dataset", "evals/dataset-hard"];
const HARD_DATASET = "evals/dataset-hard";
const HARD_GLOSSARY = "evals/glossary-hard.json";

/** Who the decisions of an imported verdicts.json are recorded by. */
const VERDICTS_RECORDER = "import:verdicts.json";

/** Every temporary directory this file made, removed in `after`. */
const temporaryDirectories: string[] = [];

after(() => {
  for (const directory of temporaryDirectories) {
    rmSync(directory, { recursive: true, force: true });
  }
});

/** A new empty directory under the system's temporary directory. */
function temporaryDirectory(): string {
  const directory = mkdtempSync(path.join(os.tmpdir(), "noetaxis-datactx-import-"));
  temporaryDirectories.push(directory);
  return directory;
}

/** Runs the built Rust binary from the repository root and returns its stdout. */
function noetaxis(args: string[]): string {
  if (!existsSync(BINARY)) {
    throw new Error(
      `The Rust binary ${BINARY} is missing: run \`cargo build -p noetaxis-cli\` in ${ROOT} first.`
    );
  }
  return execFileSync(BINARY, args, { cwd: ROOT, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
}

/** Runs the oracle's `inspect` on `folder` as a child process, which writes `folder/.datactx/`. */
function oracleInspect(folder: string): void {
  execFileSync(process.execPath, ["--import", "tsx", ORACLE_CLI, "inspect", folder], {
    cwd: ROOT,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  assert.ok(existsSync(path.join(folder, ".datactx")), `the oracle wrote ${folder}/.datactx`);
}

/**
 * A copy of the top-level regular data files of `dataset`, never its `.datactx`
 * folder or any other directory or hidden file, in `<tmp>/<dataset folder name>`,
 * so the source the import binds the graph to is the dataset's folder name.
 */
function copyDataset(dataset: string): { work: string; copy: string } {
  const work = temporaryDirectory();
  const copy = path.join(work, path.basename(dataset));
  mkdirSync(copy);
  const files = readdirSync(path.join(ROOT, dataset), { withFileTypes: true }).filter(
    (entry) => entry.isFile() && !entry.name.startsWith(".")
  );
  assert.ok(files.length > 0, `${dataset} has data files`);
  for (const file of files) {
    copyFileSync(path.join(ROOT, dataset, file.name), path.join(copy, file.name));
  }
  return { work, copy };
}

// ---- JSON ------------------------------------------------------------------------------

type Json = Record<string, unknown>;

function jsonObject(value: unknown, what: string): Json {
  assert.ok(value !== null && typeof value === "object" && !Array.isArray(value), `${what} is an object`);
  return value as Json;
}

function jsonList(value: unknown, what: string): unknown[] {
  assert.ok(Array.isArray(value), `${what} is a list`);
  return value;
}

function jsonString(value: unknown, what: string): string {
  assert.equal(typeof value, "string", `${what} is a string`);
  return value as string;
}

function readJson(file: string): Json {
  return jsonObject(JSON.parse(readFileSync(file, "utf8")), file);
}

/** The JSON document the binary prints, which ends with one newline. */
function parseDocument(output: string, what: string): Json {
  assert.ok(output.endsWith("}\n"), `the ${what} output ends with one newline`);
  return jsonObject(JSON.parse(output), what);
}

// ---- The oracle's files -------------------------------------------------------------------

interface Endpoint {
  table: string;
  column: string;
}

/** A relationship as compared: its endpoints, confidence and cardinality. */
interface ComparedRelationship {
  from: Endpoint;
  to: Endpoint;
  confidence: number | null;
  cardinality: string | null;
}

/** An entity as compared: its name, table and associations. */
interface ComparedEntity {
  name: string;
  table: string;
  belongsTo: unknown;
  hasMany: unknown;
  hasOne: unknown;
}

/** What one oracle run wrote into `<copy>/.datactx/`, read at test time. */
interface Generated {
  datactx: string;
  schema: Json;
  relationships: Json;
  semanticModel: Json;
}

function readGenerated(copy: string): Generated {
  const datactx = path.join(copy, ".datactx");
  return {
    datactx,
    schema: readJson(path.join(datactx, "schema.json")),
    relationships: readJson(path.join(datactx, "relationships.json")),
    semanticModel: readJson(path.join(datactx, "semantic-model.json")),
  };
}

function endpoint(value: unknown, what: string): Endpoint {
  const record = jsonObject(value, what);
  return { table: jsonString(record.table, `${what}.table`), column: jsonString(record.column, `${what}.column`) };
}

/** The oracle's relationshipKey: `from_table.from_column->to_table.to_column`. */
function relationshipKey(from: Endpoint, to: Endpoint): string {
  return `${from.table}.${from.column}->${to.table}.${to.column}`;
}

/** The relationships of relationships.json by key. */
function oracleRelationships(generated: Generated): Map<string, ComparedRelationship> {
  const relationships = new Map<string, ComparedRelationship>();
  jsonList(generated.relationships.relationships, "relationships.json relationships").forEach(
    (value, index) => {
      const what = `relationships.json relationship ${index}`;
      const record = jsonObject(value, what);
      const from = endpoint(record.from, `${what}.from`);
      const to = endpoint(record.to, `${what}.to`);
      const key = relationshipKey(from, to);
      assert.ok(!relationships.has(key), `relationships.json lists ${key} once`);
      relationships.set(key, {
        from,
        to,
        confidence: record.confidence as number,
        cardinality: record.cardinality as string,
      });
    }
  );
  return relationships;
}

function comparedEntity(value: unknown, what: string): ComparedEntity {
  const record = jsonObject(value, what);
  return {
    name: jsonString(record.name, `${what}.name`),
    table: jsonString(record.table, `${what}.table`),
    belongsTo: record.belongsTo,
    hasMany: record.hasMany,
    hasOne: record.hasOne,
  };
}

function oracleEntities(generated: Generated): ComparedEntity[] {
  return jsonList(generated.semanticModel.entities, "semantic-model.json entities").map((value, index) =>
    comparedEntity(value, `semantic-model.json entity ${index}`)
  );
}

// ---- The binary's output ------------------------------------------------------------------

/** A relationship of `graph show`, with its status and decision. */
interface ShownRelationship extends ComparedRelationship {
  status: unknown;
  decision: unknown;
  decidedBy: unknown;
  decidedAt: unknown;
}

function shownRelationships(show: Json): Map<string, ShownRelationship> {
  const relationships = new Map<string, ShownRelationship>();
  jsonList(show.relationships, "graph show relationships").forEach((value, index) => {
    const what = `graph show relationship ${index}`;
    const record = jsonObject(value, what);
    const key = jsonString(record.key, `${what}.key`);
    assert.ok(!relationships.has(key), `graph show lists ${key} once`);
    relationships.set(key, {
      from: endpoint(record.from, `${what}.from`),
      to: endpoint(record.to, `${what}.to`),
      confidence: record.confidence as number | null,
      cardinality: record.cardinality as string | null,
      status: record.status,
      decision: record.decision,
      decidedBy: record.decidedBy,
      decidedAt: record.decidedAt,
    });
  });
  return relationships;
}

function shownEntities(show: Json): ComparedEntity[] {
  return jsonList(show.entities, "graph show entities").map((value, index) =>
    comparedEntity(value, `graph show entity ${index}`)
  );
}

/** An inferred relationship as `graph show` must print it: no decision. */
function undecided(relationship: ComparedRelationship): ShownRelationship {
  return { ...relationship, status: "inferred", decision: null, decidedBy: null, decidedAt: null };
}

/** The nodes of the only revision of an export document. */
function revisionNodes(exported: Json): Json[] {
  const revisions = jsonList(exported.revisions, "export revisions");
  assert.equal(revisions.length, 1, "the import recorded one revision");
  const revision = jsonObject(revisions[0], "export revision 1");
  return jsonList(revision.nodes, "export revision nodes").map((value, index) =>
    jsonObject(value, `export revision node ${index}`)
  );
}

/** The properties of an exported node or item. */
function properties(node: Json): Json {
  return jsonObject(node.properties, `the properties of ${String(node.id)}`);
}

// ---- Shared steps --------------------------------------------------------------------------

/** The listing and the bytes of every file and directory under `root`, by relative path. */
function snapshot(root: string): Map<string, Buffer | "directory"> {
  const entries = new Map<string, Buffer | "directory">();
  const walk = (directory: string): void => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const full = path.join(directory, entry.name);
      const relative = path.relative(root, full);
      if (entry.isDirectory()) {
        entries.set(relative, "directory");
        walk(full);
      } else {
        assert.ok(entry.isFile(), `${relative} is a regular file or a directory`);
        entries.set(relative, readFileSync(full));
      }
    }
  };
  walk(root);
  return entries;
}

interface Imported {
  showOutput: string;
  show: Json;
  exportOutput: string;
  exported: Json;
}

/**
 * Imports `<copy>/.datactx` into the new graph file `graph`, after checking that
 * the copy, data files and `.datactx` alike, is unchanged by it, and returns the
 * `graph show` and `graph export` output.
 */
function importDatactx(copy: string, graph: string): Imported {
  assert.ok(!existsSync(graph), `${graph} does not exist yet`);
  const before = snapshot(copy);
  assert.ok(before.has(".datactx"), "the copy holds the .datactx folder");
  noetaxis(["graph", "import-datactx", path.join(copy, ".datactx"), "--graph", graph]);
  assert.deepStrictEqual(snapshot(copy), before, `the import changed nothing in ${copy}`);
  const showOutput = noetaxis(["graph", "show", "--graph", graph]);
  const exportOutput = noetaxis(["graph", "export", "--graph", graph]);
  return {
    showOutput,
    show: parseDocument(showOutput, "graph show"),
    exportOutput,
    exported: parseDocument(exportOutput, "graph export"),
  };
}

/** The `importedFrom` of a file of `generated`: its name and its `generatedAt`. */
function importedFrom(file: string, document: Json): Json {
  assert.equal(typeof document.generatedAt, "number", `generatedAt of ${file}`);
  return { file, generatedAt: document.generatedAt };
}

/**
 * Asserts that every relationship, table, column, entity, dimension and measure
 * node of the export's revision names the file it came from and that file's
 * `generatedAt`, and that the revision holds one node per item of those files.
 */
function assertNodeProvenance(exported: Json, generated: Generated, expectedKeys: Set<string>): void {
  const files: Record<string, { file: string; document: Json }> = {
    table: { file: "schema.json", document: generated.schema },
    column: { file: "schema.json", document: generated.schema },
    relationship: { file: "relationships.json", document: generated.relationships },
    entity: { file: "semantic-model.json", document: generated.semanticModel },
    dimension: { file: "semantic-model.json", document: generated.semanticModel },
    measure: { file: "semantic-model.json", document: generated.semanticModel },
  };
  const counts = new Map<string, number>();
  const relationshipKeys = new Set<string>();
  for (const node of revisionNodes(exported)) {
    const kind = jsonString(node.kind, `kind of ${String(node.id)}`);
    const origin = files[kind];
    if (origin === undefined) continue;
    counts.set(kind, (counts.get(kind) ?? 0) + 1);
    assert.deepStrictEqual(
      properties(node).importedFrom,
      importedFrom(origin.file, origin.document),
      `importedFrom of ${String(node.id)}`
    );
    if (kind === "relationship") relationshipKeys.add(jsonString(properties(node).key, `key of ${String(node.id)}`));
  }

  const tables = jsonList(generated.schema.tables, "schema.json tables").map((value, index) =>
    jsonObject(value, `schema.json table ${index}`)
  );
  const entities = jsonList(generated.semanticModel.entities, "semantic-model.json entities").map(
    (value, index) => jsonObject(value, `semantic-model.json entity ${index}`)
  );
  const total = (items: Json[], key: string): number =>
    items.reduce((sum, item) => sum + jsonList(item[key], key).length, 0);
  assert.deepStrictEqual(
    Object.fromEntries([...Object.keys(files)].map((kind) => [kind, counts.get(kind) ?? 0])),
    {
      table: tables.length,
      column: total(tables, "columns"),
      relationship: expectedKeys.size,
      entity: entities.length,
      dimension: total(entities, "dimensions"),
      measure: total(entities, "measures"),
    },
    "nodes of the revision per kind"
  );
  assert.deepStrictEqual(relationshipKeys, expectedKeys, "relationship nodes of the revision");
}

/** The copy and the generated files of one oracle run per dataset, made once. */
const inspectedDatasets = new Map<string, { work: string; copy: string; generated: Generated }>();

function inspected(dataset: string): { work: string; copy: string; generated: Generated } {
  const existing = inspectedDatasets.get(dataset);
  if (existing !== undefined) return existing;
  const { work, copy } = copyDataset(dataset);
  oracleInspect(copy);
  const result = { work, copy, generated: readGenerated(copy) };
  inspectedDatasets.set(dataset, result);
  return result;
}

// ---- Tests -----------------------------------------------------------------------------------

for (const dataset of DATASETS) {
  test(`import-datactx: the oracle's .datactx of ${dataset} imports with its relationships, entities and provenance`, () => {
    const { work, copy, generated } = inspected(dataset);
    const { show, exported } = importDatactx(copy, path.join(work, "g.db"));

    const expected = oracleRelationships(generated);
    assert.ok(expected.size > 0, `the oracle inferred relationships for ${dataset}`);
    assert.deepStrictEqual(
      shownRelationships(show),
      new Map([...expected].map(([key, relationship]) => [key, undecided(relationship)])),
      "the relationships of graph show"
    );
    assert.deepStrictEqual(shownEntities(show), oracleEntities(generated), "the entities of graph show");
    assertNodeProvenance(exported, generated, new Set(expected.keys()));
  });
}

test(`import-datactx: verdicts and the committed glossary on ${HARD_DATASET} become decisions and generated terms`, () => {
  // One accepted and one rejected key, picked from the first oracle run.
  const inferredKeys = [...oracleRelationships(inspected(HARD_DATASET).generated).keys()].sort();
  assert.ok(inferredKeys.length >= 3, `the oracle inferred at least three relationships for ${HARD_DATASET}`);
  const acceptedKey = inferredKeys[0];
  const rejectedKey = inferredKeys[inferredKeys.length - 1];

  // A second copy, with the verdicts written before the oracle runs.
  const { work, copy } = copyDataset(HARD_DATASET);
  const datactx = path.join(copy, ".datactx");
  mkdirSync(datactx);
  writeFileSync(
    path.join(datactx, "verdicts.json"),
    `${JSON.stringify(
      { verdicts: { [acceptedKey]: "accepted", [rejectedKey]: "rejected" }, overrides: [] },
      null,
      2
    )}\n`
  );
  oracleInspect(copy);
  const generated = readGenerated(copy);
  const curated = oracleRelationships(generated);
  assert.ok(!curated.has(rejectedKey), `inspect removed the rejected ${rejectedKey} from relationships.json`);
  const accepted = curated.get(acceptedKey);
  assert.ok(accepted !== undefined, `relationships.json still lists the accepted ${acceptedKey}`);

  // The committed glossary, unchanged.
  copyFileSync(path.join(ROOT, HARD_GLOSSARY), path.join(datactx, "glossary.json"));
  assert.deepStrictEqual(
    readFileSync(path.join(datactx, "glossary.json")),
    readFileSync(path.join(ROOT, HARD_GLOSSARY)),
    "glossary.json is the committed glossary, byte for byte"
  );
  const glossary = readJson(path.join(datactx, "glossary.json"));
  const entries = jsonList(glossary.entries, "glossary entries").map((value, index) =>
    jsonObject(value, `glossary entry ${index}`)
  );
  assert.equal(entries.length, 12, `${HARD_GLOSSARY} has 12 entries`);

  const imported = importDatactx(copy, path.join(work, "g.db"));
  const { show, exported } = imported;

  // Relationships: the two verdicts approved, every other one inferred.
  const decidedAt = generated.schema.generatedAt;
  const [rejectedFrom, rejectedTo] = rejectedKey.split("->").map((side) => {
    const dot = side.indexOf(".");
    return { table: side.slice(0, dot), column: side.slice(dot + 1) };
  });
  const expected = new Map<string, ShownRelationship>(
    [...curated].map(([key, relationship]) => [key, undecided(relationship)])
  );
  expected.set(acceptedKey, {
    ...accepted,
    status: "approved",
    decision: "accepted",
    decidedBy: VERDICTS_RECORDER,
    decidedAt,
  });
  expected.set(rejectedKey, {
    from: rejectedFrom,
    to: rejectedTo,
    confidence: null,
    cardinality: null,
    status: "approved",
    decision: "rejected",
    decidedBy: VERDICTS_RECORDER,
    decidedAt,
  });
  assert.deepStrictEqual(shownRelationships(show), expected, "the relationships of graph show");
  assert.deepStrictEqual(shownEntities(show), oracleEntities(generated), "the entities of graph show");
  assertNodeProvenance(exported, generated, new Set(curated.keys()));

  // The decisions of the export: both recorded by verdicts.json, and the
  // rejected relationship, known only by its key, imported from it.
  const decisions = jsonList(exported.decisions, "export decisions").map((value, index) =>
    jsonObject(value, `export decision ${index}`)
  );
  assert.deepStrictEqual(
    new Map(decisions.map((decision) => [decision.key, [decision.verdict, decision.recordedBy]])),
    new Map([
      [acceptedKey, ["accepted", VERDICTS_RECORDER]],
      [rejectedKey, ["rejected", VERDICTS_RECORDER]],
    ]),
    "the decisions of the export"
  );
  const rejectedDecision = decisions.find((decision) => decision.key === rejectedKey);
  assert.ok(rejectedDecision !== undefined, `the export holds the decision on ${rejectedKey}`);
  const rejectedNode = jsonObject(rejectedDecision.node, "the node of the rejected decision");
  assert.deepStrictEqual(
    properties(rejectedNode).importedFrom,
    { file: "verdicts.json", generatedAt: null },
    "importedFrom of the rejected relationship"
  );

  // The glossary terms of the export: generated, with their source and file.
  const terms = jsonList(exported.items, "export items")
    .map((value, index) => jsonObject(value, `export item ${index}`))
    .filter((item) => item.kind === "glossary-term");
  assert.deepStrictEqual(
    terms.map((term) => properties(term).term).sort(),
    entries.map((entry) => jsonString(entry.term, "glossary term").trim()).sort(),
    "one glossary term per glossary entry"
  );
  for (const term of terms) {
    const what = `glossary term ${String(term.id)}`;
    assert.equal(term.status, "generated", `status of ${what}`);
    const termProperties = properties(term);
    assert.equal(
      jsonObject(termProperties.provenance, `provenance of ${what}`).source,
      "finance-glossary.md",
      `provenance.source of ${what}`
    );
    assert.deepStrictEqual(
      termProperties.importedFrom,
      importedFrom("glossary.json", glossary),
      `importedFrom of ${what}`
    );
  }

  // A term-embeddings.json of arbitrary content is never read.
  writeFileSync(path.join(datactx, "term-embeddings.json"), "{ arbitrary, not JSON\n");
  const withEmbeddings = importDatactx(copy, path.join(work, "g-embeddings.db"));
  assert.equal(withEmbeddings.exportOutput, imported.exportOutput, "the export with term-embeddings.json");
  assert.equal(withEmbeddings.showOutput, imported.showOutput, "graph show with term-embeddings.json");
});
