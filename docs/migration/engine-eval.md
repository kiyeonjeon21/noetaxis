# Rust engine evaluation record

This file records the result of the Rust engine evaluation, `noetaxis eval engine`, on the two committed evaluation datasets.
It is a measured record, not a claim about any later commit: any change to the code under `crates/` after the measured commit must be followed by a new measurement and an update of this file.

## Result

| Dataset | Cases | Glossary | Result | Exit status |
| --- | --- | --- | --- | --- |
| `evals/dataset` | `evals/cases/engine.json` | none | `engine: 18/18 passed (100.0%)` | 0 |
| `evals/dataset-hard` | `evals/cases/engine-hard.json` | `evals/glossary-hard.json` | `engine: 25/25 passed (100.0%)` | 0 |

Every case of both files was reported `pass`, with no `fail` and no `error`.

## How it was measured

- Commit measured: `c01645acef4e75f68a69a417fdee8c5bff05d0fc`, the tip of the Phase 3 code.
  It holds the Data Context Graph work of the fourth and fifth milestones ([ADR 0013](../decisions/0013-data-context-graph-model-and-storage.md), [ADR 0014](../decisions/0014-knowledge-status-and-revision-semantics.md), [ADR 0015](../decisions/0015-datactx-import-and-portable-graph-export.md)) and the tests and documentation of the sixth.
  Nothing under `crates/*/src` and no manifest or lock file (`Cargo.toml`, `Cargo.lock`, `crates/*/Cargo.toml`) changes after it.
  The runs were made from a clean working tree at that commit, as `git rev-parse HEAD` printed it, with the default `--row-budget`, under which every table of both datasets is read whole.
  The commit that updates this file comes after it and changes only this file.
- Date: 2026-12-16.
- Host: macOS (`uname -sm` printed `Darwin arm64`), `rustc 1.94.1 (e408947bf 2026-03-25)`, a debug build.
- Build: `cargo build -p noetaxis-cli`.
- Commands, run from the repository root:

  ```sh
  target/debug/noetaxis eval engine
  target/debug/noetaxis eval engine --dataset evals/dataset-hard --cases-file evals/cases/engine-hard.json --glossary evals/glossary-hard.json
  ```

  The first uses the defaults `--dataset evals/dataset` and `--cases-file evals/cases/engine.json`, with no glossary.
  Each run took about ten seconds or less, exited 0 and wrote nothing into the repository.

The grading is a port of the oracle's `src/evals/run-engine.ts`, in `crates/noetaxis-core/src/intelligence/eval.rs`; no case is skipped or special-cased.
The integration tests `the_engine_suite_passes_every_case_on_the_evaluation_dataset` and `the_hard_engine_suite_passes_every_case_with_its_glossary` in `crates/noetaxis-cli/tests/eval.rs` assert the same two results in `cargo test --workspace`.

## The oracle at the same commit

At the same commit, the oracle's own suites printed the same counts: `npm run eval:engine` printed `engine: 18/18 passed (100.0%)` and `npm run eval:engine:hard` printed `engine: 25/25 passed (100.0%)`, each exiting 0.
Each also wrote its report file under the ignored `.datactx/evals/`, as the oracle does; those files were deleted after the runs.
The oracle's code and inputs (`src/`, `evals/`) are unchanged from `main`.
