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

- Commit measured: `dad60ec938c64748d4cbd64d169dd5085f0a173a`, the last commit that changes code in this milestone.
  The runs were made from a clean working tree at `b7a366ea6b86ffbc538fc8aa438c5263792c1463`, as `git rev-parse HEAD` printed it, which comes after it and changes Markdown only (`git diff --name-only dad60ec b7a366e` lists `AGENTS.md` and ADR 0011), so the code built and run is that of the measured commit.
  The commit that updates this file comes after both and changes documentation only.
- Date: 2026-12-16.
- Host: macOS (Darwin, arm64), `rustc 1.94.1`, a debug build.
- Build: `cargo build -p noetaxis-cli`.
- Commands, run from the repository root:

  ```sh
  target/debug/noetaxis eval engine
  target/debug/noetaxis eval engine --dataset evals/dataset-hard --cases-file evals/cases/engine-hard.json --glossary evals/glossary-hard.json
  ```

  The first uses the defaults `--dataset evals/dataset` and `--cases-file evals/cases/engine.json`, with no glossary.
  Each run took a few seconds and wrote nothing into the repository.

The grading is a port of the oracle's `src/evals/run-engine.ts`, in `crates/noetaxis-core/src/intelligence/eval.rs`; no case is skipped or special-cased.
The integration tests `the_engine_suite_passes_every_case_on_the_evaluation_dataset` and `the_hard_engine_suite_passes_every_case_with_its_glossary` in `crates/noetaxis-cli/tests/eval.rs` assert the same two results in `cargo test --workspace`.

## The oracle at the same commit

At the same commit, the oracle's own suites printed the same counts: `npm run eval:engine` printed `engine: 18/18 passed (100.0%)` and `npm run eval:engine:hard` printed `engine: 25/25 passed (100.0%)`.
The oracle's code and inputs (`src/`, `evals/`) are unchanged from `main`.
