# Changelog

Each release of Noetaxis has a section here, newest first, and its GitHub release takes its notes from that section.
A release pull request adds the section together with the new version in `Cargo.toml`; AGENTS.md, "Release", is the procedure.

## 0.5.0

The first release of Noetaxis, with Phases 1 to 5 of [ROADMAP.md](ROADMAP.md).
Each archive holds the two binaries, `noetaxis` and the daemon `noetaxisd`, for macOS on Apple silicon or Linux on x86_64 or ARM64.

- `noetaxis schema` and `noetaxis query` open SQLite and DuckDB databases, CSV, Parquet and JSON files, and PostgreSQL over TLS, every source read-only, with row limits and statement timeouts that are never silent.
- `noetaxis profile`, `discover`, `model`, `resolve` and `metric` profile every column, infer relationships with their confidence and evidence, build the semantic model and compile a metric to join-guarded SQL, natively on SQLite, DuckDB and PostgreSQL within a row budget.
- `noetaxis discover --graph` keeps what it learns in a Data Context Graph file, where `graph accept` and `graph reject` record decisions that survive later runs, and `graph export` and `graph import` move a graph with its history.
- `noetaxisd` keeps workspaces, sessions, sources, queries, Arrow result artifacts and a sequenced event log that outlive any client, recovers after a restart, and lets a second device enroll over TLS with a single-use token; `noetaxis daemon` is its client, on session protocol version 1 ([docs/protocol/](docs/protocol/README.md)).
- `noetaxis mcp` is an MCP server for Claude Code, Codex and other agents, with read-only discovery tools, read-only queries that run as workspace state under the daemon's query policy, and semantic corrections that wait for a person's approval ([docs/mcp/](docs/mcp/README.md)).
- Terminal blocks keep a process running in the daemon with no client attached and give a client that attaches later the exact current screen, and Agent blocks run Claude Code headless on the daemon's machine, with each tool it asks for allowed by the workspace or approved by a person.

[docs/guides/operator.md](docs/guides/operator.md) walks through all of it, and [docs/security/threat-model.md](docs/security/threat-model.md) says what a remote device or an agent can reach.
