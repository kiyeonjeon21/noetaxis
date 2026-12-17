# ADR 0001: Rust core with the TypeScript implementation as oracle

Status: Accepted (2026-12-15), superseded by ADR 0026 as far as it keeps the TypeScript oracle in the repository

## Context

The project was renamed from QueryPad to Noetaxis on 2026-12-15, and the roadmap now names Rust as the primary production core.
The earlier decision that "the engine is not rewritten" is superseded in `ROADMAP.md` ("Direction change").
Today the only implementation is the TypeScript one under `src/`, still named QueryPad, and no Rust code exists yet.
That implementation carries the capabilities the product is built on: discovery and profiling, relationship inference, the semantic model, the two curation layers, the metric compiler, the read-only agent toolkit, the MCP server and the eval harness.
The Phase 0 audit classifies each of these capabilities against source and executable tests ([audit.md](../migration/audit.md) section 2).
The same audit reproduced a deterministic baseline: `npm run check`, `npm run test:cli`, `npm run eval:engine` and `npm run eval:engine:hard` all exit 0, with 150/150 tests, 18/18 engine cases and 25/25 hard engine cases ([audit.md](../migration/audit.md) section 4).
The `.datactx/` artifacts and the two curation layers form a contract that existing users and their curation depend on ([datactx-format.md](../migration/datactx-format.md)).
The master prompt asks that the existing implementation be treated as a reference implementation and migration oracle, and that parity be shown by comparing Rust results with existing behavior on shared datasets.
A migration therefore needs a fixed point to measure against while the Rust core is built.

## Alternatives

### Keep extending the TypeScript implementation

The TypeScript implementation would remain the product, and Rust would not be introduced.
This was the QueryPad decision, and `ROADMAP.md` records it as superseded.
It does not meet the master prompt's requirement for an embeddable Rust core that the daemon, the CLI and native clients share.

### Replace the TypeScript implementation at once

The TypeScript code would move to `legacy/` or be deleted at the start, and the Rust core would be developed in its place.
This removes the oracle before anything can be measured against it, and leaves the repository without a working product until the Rust core catches up.
It also conflicts with the master prompt's instruction not to delete useful code without a verified migration path.

### Rust core beside a frozen TypeScript oracle

The Rust workspace would be added beside the TypeScript implementation, which stays where it is, keeps passing its own checks and is used as the reference for parity.
This is the chosen option.

## Choice

The Rust core is the production target, and all new product capability will be built there.
The TypeScript implementation stays at the repository root (`src/`, `test/`, `evals/`, `fixtures/`, `scripts/` and the package files), where it is today.
It is measured against and not extended: no new features are added to it, and its observable behavior, artifact formats and eval inputs are not changed to make parity easier.
Real defects found in it are still fixed, and the fix says so, as `AGENTS.md` requires.
It keeps its `querypad` runtime identifiers (the `querypad` bin and npm package name, `QUERYPAD_AI_PROVIDER`, the MCP server name, the `# QueryPad semantic model` header and the `.datactx/` directory) until the Rust CLI replaces them.
It moves to `legacy/` only after the Rust core reaches parity, and that move will be a change of its own.
Parity is judged against the reproduced Phase 0 baseline: `npm run check`, `npm run test:cli`, `npm run eval:engine` and `npm run eval:engine:hard` ([audit.md](../migration/audit.md) section 4).
Those four commands must keep exiting 0, unchanged, for as long as the TypeScript implementation is the oracle.
A Rust capability counts as at parity when it reproduces the oracle's results on the same committed datasets and case files, and keeps the artifact contract in [datactx-format.md](../migration/datactx-format.md), with semantic equivalence accepted where implementation strategies differ.
The Rust library choices that make this plan feasible are recorded in [technology-evaluation.md](../architecture/technology-evaluation.md) and decided in ADRs 0002 to 0004.

## Trade-offs

Two implementations will coexist in one repository for the length of the migration, with two toolchains and two CI jobs.
Freezing the oracle means users of the TypeScript CLI get defect fixes but no new features until the Rust CLI ships.
The oracle has known defects, for example the unredacted credential in a failed attach error ([audit.md](../migration/audit.md) section 7) and the curation gaps listed in [audit.md](../migration/audit.md) section 3.3.
Parity therefore cannot mean copying behavior blindly: a Rust capability will match the oracle where the oracle is correct, and each intentional divergence from a known defect will be named.
The TypeScript engine is coupled to DuckDB in specific places ([audit.md](../migration/audit.md) section 6 and section 8), so the Rust core cannot reuse that engine layer and will reimplement the coupled parts against its own connectors.

## Limitations

The reproduced baseline is deterministic only.
Agent eval and grounding A/B figures are previously reported and were not reproduced ([audit.md](../migration/audit.md) section 5), so they are not part of the parity baseline until they are reproduced.
Several oracle capabilities are only partially tested or experimental ([audit.md](../migration/audit.md) section 2), for example the Postgres and MySQL attach paths, so the oracle is weaker evidence for those capabilities than for the ones it tests end to end.
The definition of semantic equivalence for each capability (for example profiling numbers that depend on DuckDB type names) is left to the phase that migrates it.

## Reversibility

Until the move to `legacy/`, this decision is cheap to reverse: the TypeScript implementation is untouched at the root and keeps working on its own.
If the Rust effort stopped, the repository would still ship the TypeScript CLI as it does today.
The move to `legacy/` breaks paths in CI, scripts and documentation, so it will happen once, after parity, and stays reversible only through version control.
Retiring the `querypad` identifiers is user-visible and is the least reversible step, which is why it waits for the Rust CLI to replace them.

## Evidence

- [ROADMAP.md](../../ROADMAP.md) "Direction change (2026-12-15)": the Rust core replaces the "engine is not rewritten" decision, and the TypeScript implementation stays as reference implementation and migration oracle until parity.
- [ROADMAP.md](../../ROADMAP.md) "What carries forward": the capabilities the Rust core has to match.
- [AGENTS.md](../../AGENTS.md) "Product direction": the oracle is not changed to make parity easier, keeps its `querypad` identifiers, and the Rust workspace goes beside it under `crates/`.
- [audit.md](../migration/audit.md) section 2 "Capability inventory": the classification of every TypeScript capability.
- [audit.md](../migration/audit.md) section 4 "Reproduced baseline": the four commands, their exit codes and their summary numbers.
- [audit.md](../migration/audit.md) section 5: agent eval and A/B numbers are previously reported, not reproduced.
- [audit.md](../migration/audit.md) section 6 and section 7: the DuckDB coupling and the attach credential leak in the oracle.
- [datactx-format.md](../migration/datactx-format.md) "File overview" and "Re-application semantics": the artifact contract a reimplementation has to keep.
- [master-prompt.md](../master-prompt.md) section 2: the existing implementation is the reference implementation and migration oracle.
- [master-prompt.md](../master-prompt.md) section 4 and section 5: the primary production core is Rust and is shared by the CLI, the MCP server, the daemon and native clients.
- [master-prompt.md](../master-prompt.md) section 31: useful source code is not deleted without a verified migration path.
- [master-prompt.md](../master-prompt.md) section 23: `legacy/` appears in the proposed long-term repository structure.
- [master-prompt.md](../master-prompt.md) section 26 "Migration parity": parity is shown on shared datasets, and semantic equivalence is accepted.
- [technology-evaluation.md](../architecture/technology-evaluation.md) "Implications for Phase 1 and 2": the upstream Rust libraries the Rust core will be built on.
