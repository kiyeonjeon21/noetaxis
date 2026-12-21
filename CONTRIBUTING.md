# Contributing to Noetaxis

Thanks for your interest in contributing to Noetaxis!

## Development setup

You need [rustup](https://rustup.rs), which installs the Rust version pinned in `rust-toolchain.toml`, and a C++ compiler, which builds the embedded DuckDB.
On Linux you also need Zig 0.17.1, which builds the daemon's terminal emulator library; the "Zig" section of [AGENTS.md](AGENTS.md#zig) says how to install it.
The tests also run `jq`, which the terminal example of the site pipes into (`crates/noetaxis-cli/tests/site.rs`).

```bash
git clone https://github.com/kiyeonjeon21/noetaxis.git
cd noetaxis
cargo build
target/debug/noetaxis discover fixtures/data/*.csv
```

The first build compiles DuckDB from source and takes several minutes; later builds reuse it.

Noetaxis is a local-first, agent-native data workspace; see [ROADMAP.md](ROADMAP.md) for the plan.
[AGENTS.md](AGENTS.md) has the engineering rules, and [docs/architecture/overview.md](docs/architecture/overview.md) describes how the parts fit together.

## Project structure

```text
crates/
  noetaxis-core/      connectors, execution router, intelligence engine, Data Context Graph
  noetaxis-cli/       the noetaxis command and the minimal daemon client
  noetaxis-daemon/    noetaxisd, the persistent execution host
  noetaxis-protocol/  the session protocol's wire types
docs/                 architecture, decision records, protocol, guides
evals/                evaluation datasets and cases
fixtures/data/        small related CSV files
scripts/              PostgreSQL test server, daemon stress test, performance baseline
```

## How to contribute

1. Fork the repository
2. Create a feature branch (`git checkout -b feat/my-feature`)
3. Make your changes
4. Run the checks below
5. Commit your changes
6. Push to your fork and open a pull request

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
bash scripts/postgres-fixture.sh run cargo test --workspace
```

The last command starts a PostgreSQL server in Docker; without Docker, run `cargo test --workspace`, which skips the PostgreSQL tests.
The "Verification" section of [AGENTS.md](AGENTS.md#verification) lists every check CI runs.

## Guidelines

- Keep pull requests focused: one feature or fix each
- Follow the existing code style and conventions
- Do not edit [CHANGELOG.md](CHANGELOG.md) by hand: it is generated from `docs/releases/`, and the "Release" section of [AGENTS.md](AGENTS.md#release) says how a release is made

## Reporting issues

- Use [GitHub Issues](https://github.com/kiyeonjeon21/noetaxis/issues)
- Include steps to reproduce, expected behavior and actual behavior

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
