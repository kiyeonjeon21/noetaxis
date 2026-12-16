/**
 * End-to-end acceptance test: the whole Phase 3 scenario on evals/dataset-hard,
 * run with the built Rust `noetaxis` binary and the frozen TypeScript oracle.
 *
 * Run from the repository root:
 *
 *   cargo build -p noetaxis-cli && node --import tsx --test test/parity/acceptance.test.ts
 *
 * The sources are the top-level non-hidden regular files of evals/dataset-hard,
 * read from the directory at test time, sorted, and passed by absolute path.
 * The built binary `target/debug/noetaxis`, spawned without a shell for every
 * step, writes its graph files only into a directory made with `fs.mkdtempSync`
 * under `os.tmpdir()`:
 *
 * (a) `profile <files>` profiles one table per file, named by the file's stem;
 * (b) `discover <files> --graph <tmp>/g.db` records at least two relationships
 *     into a new graph file;
 * (c) of the keys discover printed, the first and the last in sorted order are
 *     picked at test time, the first accepted with `graph accept` and the last
 *     rejected with `graph reject`;
 * (d) a second `discover --graph` on the same graph raises the revision of
 *     `graph show`, both decided relationships stay approved with their
 *     decisions, and every other relationship is not approved and undecided;
 * (e) the oracle's `inspect`, run as a child process,
 *     `node --import tsx src/adapters/cli/index.ts inspect <copy>`, from the
 *     repository root, on a temporary copy of the data files whose `.datactx`
 *     holds a verdicts.json with the same two decisions, writes a `.datactx`
 *     folder that `graph import-datactx` imports into a new graph file with the
 *     same relationship keys, and the same status and decision per key, as the
 *     discovered graph of (d);
 * (f) `graph export` of the discovered graph, imported with `graph import` into
 *     a new graph file, exports the same bytes and shows the same bytes in
 *     `graph show`, and so does the imported graph of (e).
 *
 * No expected relationship or key is committed or hard-coded: every one is read
 * from the binary's output or from the files the oracle just wrote.
 * The listing and the bytes of evals/dataset-hard are the same before and after
 * the test, which creates no `.datactx` folder there, and the temporary directory
 * is removed at the end.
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
 * The repository root, from this file's own location, so the test does not depend
 * on the working directory it is started from. The oracle and the binary run there.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const BINARY = path.join(ROOT, "target", "debug", process.platform === "win32" ? "noetaxis.exe" : "noetaxis");
const ORACLE_CLI = "src/adapters/cli/index.ts";

const DATASET = "evals/dataset-hard";

/** Every temporary directory this file made, removed in `after`. */
const temporaryDirectories: string[] = [];

after(() => {
  for (const directory of temporaryDirectories) {
    rmSync(directory, { recursive: true, force: true });
  }
});

/** A new empty directory under the system's temporary directory. */
function temporaryDirectory(): string {
  const directory = mkdtempSync(path.join(os.tmpdir(), "noetaxis-acceptance-"));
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

/** The top-level non-hidden regular files of the dataset, sorted by name. */
function dataFiles(): string[] {
  const names = readdirSync(path.join(ROOT, DATASET), { withFileTypes: true })
    .filter((entry) => entry.isFile() && !entry.name.startsWith("."))
    .map((entry) => entry.name)
    .sort();
  assert.ok(names.length > 0, `${DATASET} has data files`);
  return names;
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

/** The JSON document the binary prints, which ends with one newline. */
function parseDocument(output: string, what: string): Json {
  assert.ok(output.endsWith("}\n"), `the ${what} output ends with one newline`);
  return jsonObject(JSON.parse(output), what);
}

/** The `key` of every relationship of a `discover` or `graph show` document, in order. */
function relationshipKeys(document: Json, what: string): string[] {
  return jsonList(document.relationships, `${what} relationships`).map((value, index) =>
    jsonString(jsonObject(value, `${what} relationship ${index}`).key, `${what} relationship ${index} key`)
  );
}

/** The knowledge state of a relationship of `graph show`. */
interface Knowledge {
  status: unknown;
  decision: unknown;
}

/** The status and decision of every relationship of a `graph show` document, by key. */
function knowledgeByKey(show: Json, what: string): Map<string, Knowledge> {
  const knowledge = new Map<string, Knowledge>();
  jsonList(show.relationships, `${what} relationships`).forEach((value, index) => {
    const record = jsonObject(value, `${what} relationship ${index}`);
    const key = jsonString(record.key, `${what} relationship ${index} key`);
    assert.ok(!knowledge.has(key), `${what} lists ${key} once`);
    knowledge.set(key, { status: record.status, decision: record.decision });
  });
  return knowledge;
}

function revisionOf(show: Json, what: string): number {
  assert.equal(typeof show.revision, "number", `the revision of ${what} is a number`);
  return show.revision as number;
}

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

/**
 * Exports `graph` into the file `document`, imports it into the new graph file
 * `restored`, and asserts that `restored` exports and shows the same bytes as
 * `graph`.
 */
function assertRoundTrip(graph: string, document: string, restored: string): void {
  const name = path.basename(graph);
  const exported = noetaxis(["graph", "export", "--graph", graph]);
  parseDocument(exported, `graph export of ${name}`);
  writeFileSync(document, exported);
  assert.ok(!existsSync(restored), `${restored} does not exist yet`);
  noetaxis(["graph", "import", document, "--graph", restored]);
  assert.equal(
    noetaxis(["graph", "export", "--graph", restored]),
    exported,
    `graph export after the round trip of ${name}`
  );
  assert.equal(
    noetaxis(["graph", "show", "--graph", restored]),
    noetaxis(["graph", "show", "--graph", graph]),
    `graph show after the round trip of ${name}`
  );
}

// ---- Test --------------------------------------------------------------------------------------

test(`acceptance: profile, discover, decide, re-run, import the oracle's .datactx and round-trip on ${DATASET}`, () => {
  const datasetDirectory = path.join(ROOT, DATASET);
  const datactxBefore = existsSync(path.join(datasetDirectory, ".datactx"));
  const datasetBefore = snapshot(datasetDirectory);
  const names = dataFiles();
  const sources = names.map((name) => path.join(datasetDirectory, name));
  const work = temporaryDirectory();

  // (a) profile: one table per source file, named by its stem.
  const profile = parseDocument(noetaxis(["profile", ...sources]), "profile");
  const tableNames = jsonList(profile.tables, "profile tables").map((value, index) =>
    jsonString(jsonObject(value, `profile table ${index}`).tableName, `profile table ${index} tableName`)
  );
  assert.deepStrictEqual(
    new Set(tableNames),
    new Set(names.map((name) => path.parse(name).name)),
    "the tables of profile are the file stems"
  );
  assert.equal(tableNames.length, names.length, "profile lists each table once");

  // (b) discover into a new graph file.
  const graph = path.join(work, "g.db");
  assert.ok(!existsSync(graph), `${graph} does not exist yet`);
  const discovered = relationshipKeys(
    parseDocument(noetaxis(["discover", ...sources, "--graph", graph]), "discover"),
    "discover"
  );
  assert.ok(discovered.length >= 2, `discover found at least two relationships on ${DATASET}`);
  assert.equal(new Set(discovered).size, discovered.length, "discover lists each key once");

  // (c) accept one relationship and reject another, picked from the output.
  const sortedKeys = [...discovered].sort();
  const acceptedKey = sortedKeys[0];
  const rejectedKey = sortedKeys[sortedKeys.length - 1];
  noetaxis(["graph", "accept", acceptedKey, "--graph", graph]);
  noetaxis(["graph", "reject", rejectedKey, "--graph", graph]);

  // (d) a second discover keeps both decisions and records a new revision.
  const revisionBefore = revisionOf(
    parseDocument(noetaxis(["graph", "show", "--graph", graph]), "graph show"),
    "graph show before the re-run"
  );
  noetaxis(["discover", ...sources, "--graph", graph]);
  const discoveredShow = parseDocument(noetaxis(["graph", "show", "--graph", graph]), "graph show");
  assert.ok(
    revisionOf(discoveredShow, "graph show after the re-run") > revisionBefore,
    "the second discover raised the revision"
  );
  const discoveredKnowledge = knowledgeByKey(discoveredShow, "graph show of the discovered graph");
  assert.deepStrictEqual(
    discoveredKnowledge.get(acceptedKey),
    { status: "approved", decision: "accepted" },
    `the accepted ${acceptedKey} after the re-run`
  );
  assert.deepStrictEqual(
    discoveredKnowledge.get(rejectedKey),
    { status: "approved", decision: "rejected" },
    `the rejected ${rejectedKey} after the re-run`
  );
  for (const [key, knowledge] of discoveredKnowledge) {
    if (key === acceptedKey || key === rejectedKey) continue;
    assert.notEqual(knowledge.status, "approved", `the status of the undecided ${key}`);
    assert.equal(knowledge.decision, null, `the decision of the undecided ${key}`);
  }

  // (e) the oracle's .datactx, with the same two verdicts, imported into a new graph.
  const copy = path.join(work, path.basename(DATASET));
  mkdirSync(copy);
  for (const name of names) {
    copyFileSync(path.join(datasetDirectory, name), path.join(copy, name));
  }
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
  const imported = path.join(work, "i.db");
  assert.ok(!existsSync(imported), `${imported} does not exist yet`);
  noetaxis(["graph", "import-datactx", datactx, "--graph", imported]);
  const importedKnowledge = knowledgeByKey(
    parseDocument(noetaxis(["graph", "show", "--graph", imported]), "graph show"),
    "graph show of the imported graph"
  );
  assert.deepStrictEqual(
    new Set(importedKnowledge.keys()),
    new Set(discoveredKnowledge.keys()),
    "the relationship keys of the imported and the discovered graph"
  );
  assert.deepStrictEqual(
    importedKnowledge,
    discoveredKnowledge,
    "the status and decision per key of the imported and the discovered graph"
  );

  // (f) export, import into an empty graph, and get the same bytes back.
  assertRoundTrip(graph, path.join(work, "g.json"), path.join(work, "r.db"));
  assertRoundTrip(imported, path.join(work, "i.json"), path.join(work, "ri.db"));

  // The dataset is unchanged, and the test made no .datactx folder in it.
  assert.equal(
    existsSync(path.join(datasetDirectory, ".datactx")),
    datactxBefore,
    `the test made no .datactx folder in ${DATASET}`
  );
  assert.deepStrictEqual(snapshot(datasetDirectory), datasetBefore, `the test changed nothing in ${DATASET}`);
});
