# ADR 0029: Workspace rust-version 1.96

Status: Accepted (2026-12-18)

## Context

[ADR 0002](0002-initial-crate-boundaries.md) gives the workspace one `rust-version`, and its rule is that the value equals the highest MSRV among the dependencies the workspace actually uses, re-applied whenever a dependency is added or its version changes; "MSRV" is the `rust-version` field a crate publishes ([technology-evaluation.md](../architecture/technology-evaluation.md), header).
Until this record the value was 1.89, set by `rusqlite` 0.44.0 (ADR 0002, "Correction"), and Phase 4 raised nothing (technology-evaluation.md, section 12, "Phase 4 audit").
`rust-toolchain.toml` pins the toolchain of local builds and CI to Rust 1.100.1.

The first Phase 5 milestone adds the daemon's PTY host and its libghostty-vt terminal through `ghostty-vt` 0.9.0+ghostty-vt.1.0.1, `pty-process` 0.5.4 and `rustix` 1.1.6 ([ADR 0028](0028-pty-host-and-terminal-emulation.md)), and with them the crates those depend on.

## Alternatives

- **Keep 1.89.**
  The workspace would declare a version below the one its own dependencies publish as their minimum.
  Rejected: it breaks ADR 0002's rule and would state something false.
- **Choose a binding with a lower MSRV.**
  `libghostty-vt` 0.2.2 publishes 1.90, but ADR 0028 rejects it for reasons that have nothing to do with its MSRV.
  Rejected.
- **Raise the value to the highest published MSRV, 1.96.**
  This is the chosen option.

## Choice

`[workspace.package]` in the root `Cargo.toml` declares `rust-version = "1.96"`, and every member inherits it.

It is set by `ghostty-vt` 0.9.0+ghostty-vt.1.0.1 and `ghostty-vt-sys` 0.9.0+ghostty-vt.1.0.1, which both publish `rust-version = "1.96"`, the highest published value among the packages of `Cargo.lock`.
The published MSRVs of the other packages this milestone adds to `Cargo.lock`, read from `cargo metadata` on 2026-12-18, are all lower:

| Package | Version | MSRV | Why it is in `Cargo.lock` |
| --- | --- | --- | --- |
| `zip` | 9.10.0 | 1.89 | build dependency of `ghostty-vt-sys` |
| `der` | 0.8.3 | 1.85 | through `ureq`, build dependency of `ghostty-vt-sys` |
| `indexmap` | 2.15.0 | 1.85 | through `zip` |
| `pem-rfc7468` | 1.0.0 | 1.85 | through `der` |
| `ureq` | 3.6.0 | 1.85 | build dependency of `ghostty-vt-sys` |
| `ureq-proto` | 0.7.2 | 1.85 | through `ureq` |
| `native-tls` | 0.2.18 | 1.80 | through `ureq`, on the macOS and Windows targets of `ghostty-vt-sys` |
| `openssl`, `openssl-macros`, `openssl-sys` | 0.10.82, 0.1.2, 0.9.118 | 1.80.0 | through `native-tls` |
| `int-enum` | 1.3.0 | 1.71 | dependency of `ghostty-vt` |
| `schannel` | 0.1.31 | 1.71.0 | through `native-tls` |
| `webpki-root-certs` | 1.0.12 | 1.71 | through `ureq` |
| `nix` | 0.32.0 | 1.69 | through `zip` |
| `constant_time_eq` | 0.6.2 | 1.66.0 | through `zip` |
| `rustix` | 1.1.6 | 1.65 | dependency of `noetaxis-daemon` and `pty-process`; already in `Cargo.lock` |
| `typed-path` | 0.13.0 | 1.65.0 | through `zip` |
| `fastrand`, `tempfile` | 2.5.0, 3.27.0 | 1.63 | through `native-tls` |
| `openssl-probe` | 0.2.2 | 1.60.0 | through `native-tls` |
| `equivalent` | 1.0.3 | 1.6 | through `indexmap` |
| `pty-process` | 0.5.4 | none published, edition 2024 | dependency of `noetaxis-daemon` |
| `cfg_aliases`, `dirs`, `dirs-sys`, `foreign-types`, `foreign-types-shared`, `option-ext`, `proc-macro2-diagnostics`, `redox_users`, `sha2` 0.10.9, `utf8-zero` | | none published | dependencies of the packages above |

The toolchain stays Rust 1.100.1, which satisfies 1.96; `rust-toolchain.toml` is unchanged.

## Trade-offs

Every crate of the workspace, `noetaxis-core` included, now declares 1.96, although only the daemon links `ghostty-vt`.
A single workspace value was ADR 0002's choice, and it makes the slowest-moving dependency set the floor for everyone; the core's own dependencies would allow 1.89.

## Limitations

- `pty-process` and ten other new packages publish no `rust-version`, so nothing but the 1.100.1 toolchain shows which compiler builds them.
- No toolchain between 1.96 and 1.100.1 has built the workspace; the declared value is the published minimum of the dependencies, not a tested one, as before.

## Reversibility

Lowering the value means dropping or downgrading `ghostty-vt`, which ADR 0028 rejects; raising it again is a one-line change that the next dependency with a higher MSRV makes under the same rule, with a record of its own.

## Evidence

- `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ghostty-vt-0.9.0+ghostty-vt.1.0.1/Cargo.toml` and `ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/Cargo.toml`, line 14: `rust-version = "1.96"` (read on 2026-12-18).
- `cargo metadata --format-version 1 --locked`, the `rust_version` field of every package, run on 2026-12-18: the highest values are 1.96 for `ghostty-vt` and `ghostty-vt-sys` and for the four members, which inherit the workspace value, then 1.89.0 for `rusqlite` and 1.89 for `zip`.
- The packages this milestone adds: the difference between the package lists of `Cargo.lock` at `862d0da` and at the commit that adds the PTY host.
- `rustc --version` with `rust-toolchain.toml`: `rustc 1.100.1 (20ddd0171 2026-11-25)`.
