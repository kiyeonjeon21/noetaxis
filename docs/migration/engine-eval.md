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

- Commit measured: `4051aca72269227e97e4425e4e700efa5ad3fa8d`, on `main` after Phase 3 was merged in pull request #32.
  It holds the Phase 3 code and the build setting of the commit before it, which compiles `libduckdb-sys` with `opt-level = 1` and without debug information in debug builds ([ADR 0007](../decisions/0007-embedded-duckdb.md), "Build time"); the code under `crates/` is that of the previous record, `c01645a`, apart from two test files.
  The runs were made from a clean working tree at that commit, as `git rev-parse HEAD` printed it, with the default `--row-budget`, under which every table of both datasets is read whole.
  The commit that updates this file comes after it and changes only this file.
- Date: 2026-12-17.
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

At the same commit, the oracle's own suites reported the same counts: the report files of `npm run eval:engine` and `npm run eval:engine:hard` held 18 of 18 and 25 of 25 cases passed, each run exiting 0.
Each also wrote its report file under the ignored `.datactx/evals/`, as the oracle does; those files were deleted after the runs.
The oracle's code and inputs (`src/`, `evals/`) are unchanged from `main`.
