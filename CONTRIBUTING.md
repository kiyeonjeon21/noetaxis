# Contributing to Noetaxis

Thanks for your interest in contributing to Noetaxis!

## Development Setup

```bash
git clone https://github.com/kiyeonjeon21/noetaxis.git
cd noetaxis
npm install
npm run querypad -- inspect ./fixtures/data
```

Noetaxis is a local-first, agent-native data workspace; see [ROADMAP.md](ROADMAP.md) for the plan.
Today the repository holds the QueryPad TypeScript implementation, which is the reference implementation for the Rust core to come.
[AGENTS.md](AGENTS.md) has the engineering rules for working on it.

## Project Structure (TypeScript implementation)

```
src/
  core/            # pure logic, zero npm deps
    discovery/     # signals, relationships, semantic-model, verdicts, explain, ...
    agent/         # agentic ask loop + context builders
    sql/ format/   # shared sql utils, result formatters
    types/         # TypeScript type definitions (incl. discovery.ts)
  engine/
    duckdb/        # native @duckdb/node-api binding: connection, load, profile
  ai/              # LLM completion, SQL generation, providers (BYOK via env)
  embed/           # embedding interface + optional Transformers.js backend
  adapters/
    cli/           # querypad CLI: index.ts (dispatch), inspect, ask, explain, ...
test/              # Node test runner specs (unit + spawn-based CLI e2e)
fixtures/data/     # sample related files for CLI inspection
```

> `src/core` must stay free of npm dependencies and browser/Node APIs; surfaces
> (`src/adapters`) depend on core/engine, never the reverse.

## Running the CLI

```bash
npm run querypad -- inspect ./fixtures/data
# writes ./fixtures/data/.datactx/ (gitignored)

npm run build && npm link   # install a real `querypad` binary from dist/
```

## How to Contribute

1. Fork the repository
2. Create a feature branch (`git checkout -b feat/my-feature`)
3. Make your changes
4. Run the local checks (`npm run check`)
5. Run `npm run test:cli` (unit + CLI e2e)
6. Commit your changes
7. Push to your fork and open a Pull Request

## Guidelines

- Keep PRs focused - one feature or fix per PR
- Follow existing code style and conventions
- Test your changes locally before submitting
- Keep `package.json`, `package-lock.json`, and the latest `CHANGELOG.md` release version in sync

## Reporting Issues

- Use [GitHub Issues](https://github.com/kiyeonjeon21/noetaxis/issues)
- Include steps to reproduce, expected behavior, and actual behavior

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
