# Workspace, Crate & Protocol Documentation

**Ticket ID:** T0007
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (REQ-D01, REQ-P01..REQ-P05, FR-S01..FR-M07)
**Status:** Todo

## Goal

Author accurate, actionable documentation for the `toolbox` workspace, the `fsm-cli` crate, and the binary/JSON protocols and CLI workflows so users and contributors can build, operate, and extend the project without reading source code.

## Affected Surfaces

- `README.md` (workspace root overview, crate index, quickstart, build/test/script commands)
- `crates/fsm-cli/README.md` (tool overview, feature matrix, CLI examples for `split`, `verify`, `merge`, repair/resume/patch recipes, exit codes)
- `docs/protocol.md` (`raw` `meta.json` schema, `embedded` `FSM1` binary frame layout, `ChunkHeader` Protobuf contract, single-pass backpatch invariants, `.merging.state.json` schema)
- `docs/usage.md` (detailed operational guide covering dual-mode workflows, hard size caps, `--filter`, `--sparse` on Linux/Windows/macOS, `--resume`, `--patch`, and troubleshooting)

## Approach

- Verify every CLI subcommand, flag name, default value, and output format against `fsm-cli --help` and subcommand `--help` outputs produced by `T0002`–`T0004`.
- Document build, test, and smoke-test invocations matching `Cargo.toml` and `scripts/build.{sh,ps1}` / `scripts/smoke-test.{sh,ps1}`.
- Keep `README.md` concise and navigational, placing deep protocol byte layouts and recovery runbooks in `docs/protocol.md` and `docs/usage.md`.

## Dependencies and Coordination

- **Blocked by:** `T0002`, `T0003`, `T0004` (CLI flags, defaults, and examples must be verified against the implemented commands).
- **Blocks:** None.
- **Coordination risks:** Coordinate script invocation examples with `T0006` (`scripts/build.{sh,ps1}`, `scripts/smoke-test.{sh,ps1}`).

## Acceptance

- [ ] Root `README.md`, `crates/fsm-cli/README.md`, `docs/protocol.md`, and `docs/usage.md` exist and contain no broken relative links.
- [ ] Every documented CLI command, option, default, and exit code matches `fsm-cli --help` / `fsm-cli <subcommand> --help` and Spec `0001`.
- [ ] `docs/protocol.md` accurately matches `proto/chunk_meta.proto`, `FSM1` byte offsets/endianness, `meta.json`, and `.merging.state.json`.

## Out of Scope

- Executable scripts and CI workflows (`T0006`).
- Generating `.grimoire/CONTEXT.md` or ADR files (not authorized).
