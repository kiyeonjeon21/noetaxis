# Noetaxis

> **Understand your data. Continue anywhere.**

A Rust-powered, local-first, agent-native data workspace with persistent intelligence, native database connectivity, and seamless cross-device sessions.

Executing queries is a solved problem.
The unsolved problem is that **people and agents don't understand their data**: which tables exist, what each field means, how datasets connect, which join is correct.
Noetaxis answers those questions first, keeps the answers as persistent, verifiable knowledge, and lets the analysis continue on whichever device you pick up next.

## Status

Noetaxis is pre-1.0: download a build of the [latest release](https://github.com/kiyeonjeon21/noetaxis/releases/latest) for macOS on Apple silicon or Linux on x86_64 or ARM64, or build it from source.
The macOS, iOS and iPadOS clients are planned, and the agent and terminal integration is delivered, with an MCP server through which an agent discovers data, runs read-only queries and proposes corrections a person approves, with persistent terminal blocks, and with Agent blocks that run Claude Code on the daemon's machine; see [ROADMAP.md](ROADMAP.md) for the phases and [docs/master-prompt.md](docs/master-prompt.md) for the full vision.

The foundation (Phase 1), connectivity and execution (Phase 2) and data intelligence (Phase 3) are delivered, and the persistent daemon and session protocol (Phase 4) in [pull request #34](https://github.com/kiyeonjeon21/noetaxis/pull/34).
Agent and terminal integration (Phase 5) is delivered: `noetaxis mcp` serves an agent read-only discovery tools, a tool that runs a read-only query as workspace state, under a query policy the daemon enforces, and a tool that proposes a semantic correction only a person's approval applies, and the daemon runs persistent terminal blocks that any client reattaches to and Claude Code sessions as Agent blocks that any client continues.
The Rust workspace builds two binaries, `noetaxis` and the daemon `noetaxisd`.
`noetaxis` has fifty-five commands, counting each subcommand of `eval`, `graph` and `daemon` as one command: the fourteen below, one per line, the forty of its `daemon` group, the client of `noetaxisd` described further down, and `mcp`, the MCP server described after it.

```bash
cargo build
target/debug/noetaxis schema <SOURCE>                                  # every table and view of one source, with columns and constraints
target/debug/noetaxis query [OPTIONS] <SOURCE>... <SQL>                # one read-only query, printed as tab-separated rows
target/debug/noetaxis profile [OPTIONS] <SOURCE>...                    # the column profiles of every table, as one JSON document
target/debug/noetaxis discover [OPTIONS] [--graph <FILE>] <SOURCE>...  # the declared and inferred relationships between the tables, as one JSON document; with --graph, also recorded into a graph file
target/debug/noetaxis model [OPTIONS] <SOURCE>...                      # the semantic model: entities, dimensions, measures and associations, as one JSON document
target/debug/noetaxis resolve [OPTIONS] --term <TERM> <SOURCE>...      # the entities, columns and measures a business term names, as one JSON document
target/debug/noetaxis metric [OPTIONS] --metric <NAME> <SOURCE>...     # the SQL a measure compiles to, grouped by each --dimension <NAME>, or a refusal
target/debug/noetaxis eval engine [OPTIONS]                            # the deterministic engine evaluation of a dataset directory against a case file
target/debug/noetaxis graph show --graph <FILE>                        # what a graph file knows: its relationships and entities, with status, decision and confidence
target/debug/noetaxis graph accept --graph <FILE> <KEY>                # record that a relationship of the graph is real
target/debug/noetaxis graph reject --graph <FILE> <KEY>                # record that a relationship of the graph is wrong
target/debug/noetaxis graph import-datactx [OPTIONS] --graph <FILE> <DIR>  # bring a .datactx folder written by the retired TypeScript CLI into a graph file, its verdicts as decisions
target/debug/noetaxis graph export --graph <FILE>                      # the whole graph as one portable, versioned JSON document
target/debug/noetaxis graph import --graph <FILE> <EXPORT>             # read such a document back into an empty graph file
```

`schema`, `query`, `profile`, `discover`, `model`, `resolve`, `metric` and `eval engine` open sources.
A source is a SQLite database, a DuckDB database file, a CSV, Parquet or JSON file, or a `postgres://` or `postgresql://` URL; `eval engine` reads the data files of one dataset directory.
The six `graph` subcommands open no source: they read and write only the graph file named with `--graph`, and the folder or document they import.
A query runs where its data lives: a SQLite database on SQLite, a PostgreSQL database natively on its server, and a DuckDB database file or one or more data files on embedded DuckDB.
Several data files are queried together, each as a view named by its file stem, so `users.csv` and `payments.csv` can be joined as `users` and `payments`.
`noetaxis query --route` prints which engine would run the query, on which sources and why, and exits without running it.
A PostgreSQL URL connects over TLS with `sslmode=verify-full` by default, and its password comes from the URL or from `PGPASSWORD` and is never printed.

Every source is opened read-only, and any statement that could write is refused with an error; on PostgreSQL every query also runs in a read-only transaction.
`noetaxis query` takes five limit flags: `--max-batch-rows`, `--max-rows`, `--statement-timeout-ms`, `--duckdb-memory-limit` and `--duckdb-threads`.
A limit that is hit is never silent: the rows printed before it stay on stdout and the limit is reported on stderr.
The exit status is 0 when the query printed its whole result, 1 on an error, 2 on a usage error, 3 when `--max-rows` cut the result off and 4 when `--statement-timeout-ms` stopped the query.
`noetaxis query --help` documents every flag, the output format and these statuses.

Its limits are deliberate for now.
A database is queried alone: a database together with any other source, such as a PostgreSQL URL with a CSV file, is refused, because cross-source execution comes in Phase 8.
`noetaxis profile`, `discover`, `model`, `resolve`, `metric` and `eval engine` are the data intelligence of Phase 3: column profiling, relationship discovery, the semantic model with verdicts and glossary curation, term resolution, the metric compiler and a deterministic engine evaluation.
They take the same limit flags as `query`.
Profiling and discovery run natively on SQLite, DuckDB and PostgreSQL within a row budget (`--row-budget`), mark every statistic exact, sampled or estimated, and report declared foreign keys apart from inferred relationships.
`model`, `resolve` and `metric` take a verdicts file with `--verdicts` and a glossary file with `--glossary`, and `metric` refuses a request that would fan the measure out or join a table through more than one key.
`noetaxis eval engine` passes 18/18 cases on `evals/dataset` and 25/25 on `evals/dataset-hard` with its glossary, as [docs/migration/engine-eval.md](docs/migration/engine-eval.md) records.

No command writes to a source.
What Noetaxis learns about a source is kept only in a graph file you name with `--graph <FILE>`, and without that flag nothing is stored.
`discover --graph` records each run as a new revision of a Data Context Graph: one SQLite file, at the path you name, of tables, columns, relationships and entities, each with a status such as `inferred` or `approved`.
`graph accept` and `graph reject` record your decision on one relationship, and later runs keep it, flagging it as stale when the data no longer supports it.
`graph import-datactx` brings in a `.datactx/` folder that the retired TypeScript CLI wrote, and `graph export` and `graph import` move a whole graph, with its history, to another file without loss.
An end-to-end acceptance test, `crates/noetaxis-cli/tests/typescript_acceptance.rs`, runs these steps on `evals/dataset-hard` with the built binary.
[docs/capability-matrix.md](docs/capability-matrix.md) names the test behind each Rust capability, and the "Verification" section of [AGENTS.md](AGENTS.md#verification) lists the commands that run them.

Phase 4 adds `noetaxisd`, the persistent execution host, and session protocol version 1, specified with an example of every message in [docs/protocol/](docs/protocol/README.md).
The daemon keeps workspaces, sessions, registered sources, SQL blocks, queries, their result artifacts and a sequenced event log in one state directory, runs and cancels queries on the same router and connectors as the CLI, and keeps running work when a client disconnects.
After a restart, even after `kill -9`, it records every query it had not finished as `interrupted`, never runs it again, and serves everything committed before with the same IDs and sequence numbers.
A local client reaches it on a loopback listener with a token the daemon writes into its owner-only state directory, and with `--remote-listen` a device on another machine reaches it over TLS, after enrolling once with a single-use token and pinning the daemon's certificate fingerprint.
Query results travel apart from the events, as Arrow IPC pages of an artifact.
Start the daemon, then talk to it from another terminal:

```bash
cargo build
target/debug/noetaxisd --state-dir <STATE_DIR> run                          # prints `noetaxisd ready listen=<HOST:PORT> state-dir=<STATE_DIR>` and serves until SIGTERM or SIGINT
target/debug/noetaxis daemon --state-dir <STATE_DIR> workspace create demo  # one client command: prints the `idempotency-key <KEY>` it sent, then `ok <WORKSPACE_ID> seq=1`
```

The `daemon` group of `noetaxis` works on workspaces, sessions, sources, SQL blocks, queries, artifacts, approvals, terminal blocks and Agent blocks, attaches to a session, prints a snapshot, follows the event stream and enrolls a device, and `noetaxisd` itself also issues enrollment tokens, lists and revokes devices, grants and revokes their terminal input, and backs up, exports and restores its state directory.
[docs/guides/operator.md](docs/guides/operator.md) walks through starting the daemon, working with a workspace, enrolling a device, opening and reattaching to terminal blocks, pointing an agent at `noetaxis mcp`, running Codex in a terminal block with `noetaxis mcp` for that run only, answering approvals, working with a Claude Code Agent block, backing up, exporting and restoring, and stopping it.
[docs/security/threat-model.md](docs/security/threat-model.md) states what the daemon defends against, the agent queries, approvals, terminal blocks and Agent blocks of Phase 5 included, and what it leaves open.
The test `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` in `crates/noetaxis-cli/tests/daemon_slice.rs` runs all 18 steps of the vertical slice in section 28 of [docs/master-prompt.md](docs/master-prompt.md) with two clients, one local and one enrolled device, and an agent speaking MCP, on one workspace with a PostgreSQL source and a local dataset.
[docs/performance/phase-4-baseline.md](docs/performance/phase-4-baseline.md) records the daemon's startup time, idle memory, binary size and added query latency on one machine as a baseline, measured with `scripts/perf-baseline.sh`.
[docs/performance/phase-5-baseline.md](docs/performance/phase-5-baseline.md) records, with the same script, the latency of a query through the `execute_query` MCP tool, the echo latency and snapshot size and time of a terminal block, the idle memory with one terminal and one Agent block, and the binary sizes of `noetaxisd` and `noetaxis`, also as a baseline and not as targets.

Phase 5 adds `noetaxis mcp`, a Model Context Protocol server over stdio that an external agent launches as a child process.
It is bound to one workspace and one open session of a running `noetaxisd`, reaches the daemon as a local client or as an enrolled device, and offers nine read-only discovery tools: list the sources, describe the schema and a table, list relationships, read the semantic model and its metric definitions, resolve a business term, validate SQL without running it, and retrieve verified knowledge, the items a source declares or a person approved.
It also offers two query tools.
`execute_query` runs one read-only statement as a query of the bound session: the daemon records its SQL block, query, result artifact and Table block in the workspace, attributed to the principal it authenticated, the local owner or the enrolled device, so every attached client sees the agent's result, and the tool answers the query's IDs, its schema, its row count and a preview of its first rows, never the whole result.
`inspect_artifact` reads a page of an artifact of the workspace by offset and limit.
The daemon decides every agent query by the workspace's query policy, which caps the rows and bytes a result keeps and denies a statement past its timeout or a source outside the allowed set, with finite defaults; only `noetaxisd workspace policy` on the daemon's machine changes it, and a write is refused under any policy.
Every result is bounded by an items cap and a bytes cap and says with `truncated` whether it was cut, and every failure is a tool result with a stable error code.

```bash
target/debug/noetaxis mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID>  # what an agent launches; stdout carries only MCP messages
```

[docs/mcp/](docs/mcp/README.md) documents how to launch it, locally and as an enrolled device, and every tool with its input schema, caps and an example, and the operator guide shows how to point an agent at it for one session without changing the agent's global configuration.
`propose_semantic_correction` proposes a verdict on a relationship of a discovered source and waits: only a person's approval with `noetaxis daemon approval`, on the daemon's machine or an enrolled device, writes it to the graph, and an unanswered proposal is denied by its timeout.

Phase 5 also adds persistent terminal blocks.
A client creates one in a session, `noetaxisd` runs its process on a pseudo-terminal of its own and keeps it running with no client attached, every client sees the same output, and a client that attaches later, on another device too, gets the exact current screen, a full-screen program's included, and follows the output from there with no byte missing or repeated.
The scrollback is bounded, a restart records a running terminal `interrupted` with its last screen and starts nothing, the process gets only the environment variables the client names, and an enrolled device types into a terminal only after the owner grants it terminal input with `noetaxisd device grant-terminal-input`.

```bash
target/debug/noetaxis daemon --state-dir <STATE_DIR> terminal create <SESSION_ID> --env PATH -- /bin/sh  # prints `ok <TERMINAL_ID> seq=<N>` and the terminal's line
target/debug/noetaxis daemon --state-dir <STATE_DIR> terminal attach <TERMINAL_ID>                       # repaints the current screen, then follows and types into it; Ctrl-] detaches
```

Phase 5 also adds Agent blocks.
A client creates one in a session with a first message, and `noetaxisd` runs the Claude Code installed on its machine headless, one process per turn, with a Noetaxis MCP server of the block's own and never a flag that skips Claude Code's permission checks.
Claude Code's messages, tool calls and results, session and turn results become a transcript and events every attached client reads, and a message from any client, an enrolled device included, continues the same Claude Code session.
Each tool Claude Code asks about is allowed by the workspace's allow list, which only `noetaxisd workspace approvals set` changes, or waits for a person's approval with `noetaxis daemon approval`, and the timeout denies it; a restart records a running block `interrupted` and starts nothing until a client resumes it.

```bash
target/debug/noetaxis daemon --state-dir <STATE_DIR> agent create <SESSION_ID> --message 'Which regions had sales in November?'  # prints `ok <BLOCK_ID> seq=<N> state=running`
target/debug/noetaxis daemon --state-dir <STATE_DIR> agent transcript --follow <BLOCK_ID>                                         # prints each transcript item as it is recorded, until the turn ends
```

[ADR 0041](docs/decisions/0041-claude-code-adapter.md) records how the daemon runs Claude Code, every flag it passes with its source, and what a device that drives an Agent block can reach.

Noetaxis has no embeddings, agent loop of its own or native client yet, and does not render the semantic model as YAML, explain it in prose or export it to OKF.

## How relationship discovery works

For every table, Noetaxis computes a statistical profile: row count, null percentage, distinct count, ranges and top values.
It then identifies primary-key candidates (unique and non-null), prunes likely foreign-key pairs by name similarity and type compatibility, and runs a value-overlap query for each survivor.
A confidence score blends four signals, value overlap (dominant), name similarity, type match and cardinality shape, and each foreign column keeps only its single strongest target, so overlapping integer id ranges do not produce false positives.

## Coming from the TypeScript CLI

Noetaxis succeeds a TypeScript CLI and MCP server from the same repository.
That implementation is retired ([ADR 0026](docs/decisions/0026-retire-the-typescript-oracle.md)); its last source, with its documentation, is at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final).
Its `ask` agent, embeddings, `enrich`, `explain`, OKF export and MySQL support have no counterpart here yet, so install it from that tag if you need them.
Its MCP server's successor is `noetaxis mcp`, whose tools are new: `execute_query` runs a read-only query as the old server's `run_sql` did, now recorded in the daemon's workspace, and nothing runs a metric as `query_metric` did yet.
`noetaxis graph import-datactx` brings a `.datactx` folder it wrote, with your verdicts and glossary, into a graph file.

## Releases

Noetaxis is a local-first tool, not a hosted SaaS.
Each [release](https://github.com/kiyeonjeon21/noetaxis/releases) has an archive with `noetaxis` and `noetaxisd` for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, a `SHA256SUMS` file, and its notes, which [CHANGELOG.md](CHANGELOG.md) collects for every release.
A release is published when a merge into `main` raises the version in `Cargo.toml`.
The site, [noetaxis.dev](https://noetaxis.dev), is `site/index.html`, published on every merge that changes it.
The retired browser app remains readable at the `web-final` tag.

## Contributing

Contributions are welcome! Feel free to open issues and pull requests. See
[CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT

---

Built by [@vericontext](https://x.com/vericontext)
