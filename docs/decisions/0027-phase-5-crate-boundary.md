# ADR 0027: Phase 5 crate boundary

Status: Accepted (2026-12-18)

## Context

Phase 5 of [master-prompt.md](../master-prompt.md) section 27 is "Agent and terminal integration": MCP capabilities, supported external agents, persistent PTY sessions, structured analytical artifacts, and agent permissions and approvals.
Section 17 separates PTY ownership, terminal process management, terminal emulation state and terminal rendering, and says the execution host owns the terminal process while clients render the terminal state and send authorized input.
Section 18 asks for an MCP server, PTY integration of external agents, structured agent adapters where official interfaces exist, and an explicit policy for unattended agent execution.
Section 23 lists `noetaxis-terminal`, `noetaxis-agent` and `noetaxis-mcp` in a long-term layout that it calls a target and not an instruction.

The workspace has four members: `noetaxis-core`, `noetaxis-cli`, `noetaxis-daemon` and `noetaxis-protocol` ([ADR 0016](0016-daemon-crate-boundary-and-process-model.md)).
[ADR 0002](0002-initial-crate-boundaries.md) splits out a crate only when one of five criteria holds: a second consumer that needs part of a crate without the rest, a heavy or native dependency that would otherwise reach the core's default build, an independent version, a platform boundary, or a measurable compile time or ownership bottleneck; it forbids placeholder crates.
The CLI already holds the client of the daemon, the `noetaxis daemon` subcommands on `noetaxis-protocol` and their client transport, and never depends on `noetaxis-daemon` (ADR 0016, "The minimal client").

The first Phase 5 milestone adds the PTY host and its terminal emulation, nothing else; [ADR 0028](0028-pty-host-and-terminal-emulation.md) records how they work.
This record decides where they live, and where the three other Phase 5 parts the later milestones add will live: the MCP server, the Claude Code adapter and the policy engine.

## Alternatives

### Where the PTY host and terminal emulation live

- **A module of `noetaxis-core`.**
  The core would link a native terminal library, a PTY crate and an async runtime.
  Rejected: section 4.1 of the master prompt forbids the core to depend on a particular terminal emulator, and ADR 0002's second criterion exists to keep native dependencies out of the core.
- **A new crate `noetaxis-terminal`.**
  Its only consumer would be the daemon, which owns PTYs and processes by section 17.
  No ADR 0002 criterion holds: there is no second consumer, the native dependency stays out of the core either way, the crate would have the daemon's version, the daemon is already the platform-specific part, and no compile time bottleneck has been measured.
  It would also give `cargo test -p noetaxis-terminal` a feature set of its own, which on a cold target directory can resolve build units the workspace commands do not share, the problem [ADR 0007](0007-embedded-duckdb.md), "Build time", records for `libduckdb-sys`.
  Rejected for now; "Reversibility" names the criterion that would revive it.
- **A module of `noetaxis-daemon`.**
  This is the chosen option.

### Where the MCP server lives

- **Inside `noetaxisd`, on its listener.**
  The MCP server would reach the execution host's internals directly, and any MCP client would be one more kind of client of the daemon that the session protocol does not describe.
  Rejected: section 14 makes the session protocol the contract between the daemon and everything that talks to it, and section 18 lists MCP as one integration strategy among several, not as a second protocol of the daemon.
- **A new crate `noetaxis-mcp` with a binary of its own.**
  It would need the daemon client, which today is code of the `noetaxis` binary crate that nothing can depend on, so the client would first move into a library crate, and the MCP crate itself would meet no ADR 0002 criterion beyond holding the MCP SDK.
  Rejected for now, for the same reason ADR 0016 rejected a separate client binary.
- **A module `mcp` of `noetaxis-cli`, run as a subcommand of `noetaxis`.**
  This is the chosen option.

### Where the Claude Code adapter and the policy engine live

- **In the MCP server or in the CLI.**
  An agent run must outlive every client (section 13: the daemon owns agent processes and PTY sessions, and clients disconnect without interrupting work), and a permission check that a client performs can be skipped by another client.
  Rejected.
- **New crates `noetaxis-agent` and `noetaxis-policy`.**
  Each would have the daemon as its only consumer, so no ADR 0002 criterion holds.
  Rejected for now.
- **Modules of `noetaxis-daemon`.**
  This is the chosen option.

## Choice

### Where each Phase 5 part lives

| Part | Location | ADR 0002 criterion | Created by |
| --- | --- | --- | --- |
| PTY host and terminal emulation | module `terminal` of `noetaxis-daemon` (`src/terminal.rs` with `terminal/pty.rs`, `terminal/emulator.rs` and `terminal/snapshot.rs`) | none: no new crate | the first Phase 5 milestone, this one |
| MCP server | module `mcp` of `noetaxis-cli`, run as a `noetaxis` subcommand that the milestone names | none: no new crate | the Phase 5 milestone that adds the MCP server |
| Claude Code adapter | module `agent` of `noetaxis-daemon` | none: no new crate | the Phase 5 milestone that adds the Claude Code adapter |
| Policy engine | module `policy` of `noetaxis-daemon`; the wire types of policies and approvals in `noetaxis-protocol` | none: no new crate | the Phase 5 milestone that adds policies and approvals |

Phase 5 plans no new crate, so no new crate needs a criterion or a creating milestone.
The workspace keeps its four members, each with real code and tests, and nothing is created for a later milestone: this milestone adds only the module `terminal`, and the modules `mcp`, `agent` and `policy` do not exist until the milestones above add them.
A later milestone that wants a new crate instead needs its own record with the ADR 0002 criterion that holds then.

### The PTY host and terminal emulation

The module `terminal` of `noetaxis-daemon` holds the PTY, the child process on it, the libghostty-vt terminal that follows the child's output, and its snapshots.
Its dependencies, `ghostty-vt`, `pty-process`, `rustix` and Tokio's `io-util` and `process` features, are in the daemon's manifest only.
None of `noetaxis-core`, `noetaxis-cli` and `noetaxis-protocol` depends on them: `cargo tree -p <member> -i <crate> --target all -e normal` finds no path from any of the three to `ghostty-vt` or `pty-process`, and none from the CLI to `rustix`.
The module is not yet wired into the service, the protocol, the store or `noetaxisd`; the milestones that add terminal blocks do that.

### The MCP server

The MCP server is a surface, like the CLI ([overview.md](../architecture/overview.md), "Surfaces").
It reaches the daemon only through `noetaxis-protocol` and a client of it, the same client the `noetaxis daemon` subcommands use, and never through `noetaxis-daemon` or any internal of the daemon: it is a module of a crate that does not depend on the daemon crate.
Every tool it offers is an operation of the session protocol, so whatever an agent does through it, a person can do through the protocol as well (section 4.3), and every check the daemon makes, the policy engine's included, applies to it.
The MCP SDK and its transports are a dependency of the CLI only, and the milestone that adds the server records them in [technology-evaluation.md](../architecture/technology-evaluation.md).

### The Claude Code adapter

The adapter runs on the execution host, inside the daemon, so an agent run keeps going when its clients disconnect, as a query does.
It uses the PTY host of the module `terminal` where it runs the agent's own command-line interface, and the milestone that adds it records which official interface of Claude Code it uses beside that.
What it exposes travels to clients over the session protocol.

### The policy engine

The policy engine runs in the daemon, at the one place every client's request passes through, so no client, the MCP server included, can skip it.
The daemon keeps the policies and the approval records in its workspace store; the requests, records and events of approvals that clients see are types of `noetaxis-protocol`, added by that milestone.

### `noetaxis-core`

`noetaxis-core` gains no agent, terminal, network or async-runtime concern in Phase 5 or because of this record.
In this milestone its manifest and its sources are unchanged: `git diff 862d0da -- crates/noetaxis-core` is empty.

## Trade-offs

Keeping the PTY host in the daemon makes every build of the daemon link libghostty-vt, and on Linux build it from source with Zig ([ADR 0028](0028-pty-host-and-terminal-emulation.md)), even for a test that only touches the store.
In exchange the daemon's test command and the workspace commands share one set of build units, and no crate exists whose only consumer is the daemon.
Putting the MCP server in the CLI makes the `noetaxis` binary carry the MCP SDK, which a person who never runs an agent does not need; it gives users one command and reuses the client the CLI already has.
Three more modules in the daemon make it the largest crate of the workspace, and the boundary between them is a module boundary, which nothing in the type system enforces, as ADR 0002 notes for features.

## Limitations

- The locations of the MCP server, the adapter and the policy engine are decided before any of their code exists; the milestones that build them may find a criterion that holds and then need a record of their own.
- Which official interface of Claude Code the adapter uses is not decided here and not verified; no fact about Claude Code is relied on in this record.
- Building libghostty-vt from source adds compile time to the daemon on Linux: the `rust` job of CI run 50234795558 at commit fe34ce1 took about 4 minutes longer than the run before the module, nearly all of it in the `Lint` step ([ADR 0028](0028-pty-host-and-terminal-emulation.md), "CI").

## Reversibility

Moving the module `terminal` into a crate `noetaxis-terminal` is a mechanical change: the module moves with its three files, its tests move with it, and the daemon's manifest names the new crate instead of `ghostty-vt`, `pty-process` and `rustix`.
ADR 0002's fifth criterion would justify it if the Linux build of libghostty-vt becomes a measurable part of the daemon's compile time, and its first criterion if a second consumer, such as a terminal client library, needs the emulator without the daemon.
Moving the MCP server into a crate of its own needs the daemon client in a library first; the first criterion holds for that library as soon as a second consumer of the client exists.
Nothing depends on the modules `mcp`, `agent` and `policy` yet, so their locations can change freely until the milestones that add them.

## Evidence

- [master-prompt.md](../master-prompt.md) sections 4.1, 13, 14, 17, 18, 23 and 27: the core depends on no particular terminal emulator, the daemon owns agent processes and PTY sessions, the session protocol is the contract with clients, MCP is one integration strategy, unattended agent execution needs an explicit policy, the long-term crate layout is a target, and Phase 5 is agent and terminal integration.
- [ADR 0002](0002-initial-crate-boundaries.md), "Choice": the five split criteria and the rule against placeholder crates; [ADR 0016](0016-daemon-crate-boundary-and-process-model.md), "Phase 4 crates" and "The minimal client": the daemon's criterion, the protocol crate, and the client in the CLI.
- The module `terminal`: `crates/noetaxis-daemon/src/terminal.rs`, `src/terminal/pty.rs`, `src/terminal/emulator.rs` and `src/terminal/snapshot.rs`, with the tests `crates/noetaxis-daemon/tests/terminal.rs` and `tests/terminal_leaks.rs` that [ADR 0028](0028-pty-host-and-terminal-emulation.md), "Evidence", names.
- Dependency isolation, run on 2026-12-18 at the commit that added the module: `git diff 862d0da -- crates/noetaxis-core` prints nothing; `cargo tree -p noetaxis-core -i ghostty-vt --target all -e normal`, and the same for `pty-process` and `rustix`, and for `noetaxis-protocol`, report that the package is not in their dependency graph; for `noetaxis-cli`, `ghostty-vt` and `pty-process` are not in its graph and `cargo tree -p noetaxis-cli -i rustix --target all -e normal` prints nothing.
- The members of the root `Cargo.toml` are still the four crates of ADR 0016.
