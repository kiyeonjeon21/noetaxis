# ADR 0026: Retire the TypeScript oracle

Status: Accepted (2026-12-18); amended 2026-12-19, when the tag `querypad-final` was renamed `typescript-final` and the captured folder and the three ported tests were renamed with it, their contents unchanged

## Context

[ADR 0001](0001-rust-core-typescript-oracle.md) kept the TypeScript implementation, QueryPad, in the repository as a frozen oracle, so that the Rust core had a fixed point to be measured against.
Phase 3 ported its deterministic intelligence, and three test files in `test/parity/` compared the Rust binary with the running oracle on the CSV fixtures and both evaluation datasets.
Those comparisons pass, and Phase 4 built the daemon, the protocol and the client, which have no TypeScript counterpart to compare with.
Keeping the oracle has a cost: a second toolchain, two CI jobs, frozen names and formats, and a repository whose README mostly documents a program that is no longer developed.
What the oracle still proves is a fixed set of outputs for fixed inputs, which does not need a running program.

## Alternatives

### Keep the oracle until every capability is ported

The agent loop, the MCP server, embeddings, `enrich`, `explain`, OKF export and MySQL support have no Rust counterpart yet.
None of them is covered by a parity test, and their Rust versions will be designed for the daemon rather than copied, so a running oracle would not check them.
Their source is as readable at a tag as on `main`.

### Move it to `legacy/`, as ADR 0001 planned

This keeps the second toolchain and its CI job, or leaves code in the tree that nothing builds.

### Delete it together with its parity tests

This is the simplest change, but a later change to the engine could then drift from the behavior Phase 3 proved, and nothing would notice.

### Delete it and keep its output

This is the chosen option.

## Choice

The TypeScript implementation and its tooling are removed from `main`: `src/`, `test/`, the npm, TypeScript, tsup and ESLint files, the version check script with the Codex hook that ran it, and the `verify` and `parity` CI jobs.
Its last source is at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final), as the retired browser app is at `web-final`.

Before the removal, the oracle ran once more, at commit 01473a87b16403848faa530d65523ca6307c5927, on the three datasets, and its output is committed in `crates/noetaxis-cli/tests/fixtures/typescript-final/`, whose README says how each file was made.
`typescript_parity.rs`, `typescript_import.rs` and `typescript_acceptance.rs` in `crates/noetaxis-cli/tests/` port the three parity files and compare the built binary with that output.
The captured files are never edited or regenerated.

These stay, because Rust code and tests use them: `evals/`, `fixtures/`, the `.datactx` import of [ADR 0015](0015-datactx-import-and-portable-graph-export.md) and the format document it follows.
The agent cases in `evals/cases/` stay for the agent evaluation of Phase 5.

Documents and code comments keep saying "the oracle" and naming its files where they record where a behavior comes from; both mean the source at the tag.

## Trade-offs

Until Phase 5 and later phases build them, `main` has no agent, MCP server, embeddings, `enrich`, `explain`, OKF export or MySQL support, and someone who needs them installs QueryPad from the tag, without further fixes.
A comparison on new input needs a checkout of the tag.

## Limitations

The captured output covers the inputs the parity tests used and no others.
The comparison of the engine versions each side reports is dropped, since it only described the running oracle.
The agent evaluation and grounding A/B results in `docs/history/` and `ROADMAP.md` can be reproduced only from the tag.

## Reversibility

Nothing is lost: the tag holds the whole implementation with its tests, and restoring it is a checkout of those paths and the two CI jobs.

## Evidence

- `crates/noetaxis-cli/tests/typescript_parity.rs`, `typescript_import.rs` and `typescript_acceptance.rs`: the ported comparisons.
- The commit that adds them keeps the oracle, so the TypeScript parity tests and their ports run on the same code there.
